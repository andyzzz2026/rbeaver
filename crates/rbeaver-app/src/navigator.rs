//! Lazy-loaded Database Navigator sidebar panel (`Connections`).

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::tree::{Tree, TreeEntry, TreeEvent, TreeItem, TreeState};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rbeaver_core::{
    DatabaseInfo, EngineKind, EventInfo, RoutineInfo, SequenceInfo, TableInfo, TriggerInfo,
    ViewInfo, format_compact_size,
};
use uuid::Uuid;

use crate::pipeline::{RetryPolicy, run_db_op};
use crate::state::{
    AppState, AppStateEvent, ConnectionDialogMode, engine_short_badge, env_tag_color,
};
use crate::ui::components::badge_pill;
use crate::ui::theme::UiTokens;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FolderKind {
    Tables,
    Views,
    Procedures,
    Triggers,
    Events,
    Sequences,
}

impl FolderKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tables => "tables",
            Self::Views => "views",
            Self::Procedures => "procedures",
            Self::Triggers => "triggers",
            Self::Events => "events",
            Self::Sequences => "sequences",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "tables" => Some(Self::Tables),
            "views" => Some(Self::Views),
            "procedures" => Some(Self::Procedures),
            "triggers" => Some(Self::Triggers),
            "events" => Some(Self::Events),
            "sequences" => Some(Self::Sequences),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Tables => "Tables",
            Self::Views => "Views",
            Self::Procedures => "Procedures & Functions",
            Self::Triggers => "Triggers",
            Self::Events => "Events",
            Self::Sequences => "Sequences",
        }
    }

    fn icon(self) -> LucideIcon {
        match self {
            Self::Tables => LucideIcon::Table2,
            Self::Views => LucideIcon::Eye,
            Self::Procedures => LucideIcon::FileCode,
            Self::Triggers => LucideIcon::Zap,
            Self::Events => LucideIcon::Clock,
            Self::Sequences => LucideIcon::Hash,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavFilterScope {
    #[default]
    All,
    Connection,
    Database,
    Schema,
    Table,
}

impl NavFilterScope {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Connection,
        Self::Database,
        Self::Schema,
        Self::Table,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Connection => "Connection",
            Self::Database => "Database",
            Self::Schema => "Schema",
            Self::Table => "Table",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Connection => "Conn",
            Self::Database => "DB",
            Self::Schema => "Schema",
            Self::Table => "Table",
        }
    }

    pub fn icon(self) -> LucideIcon {
        match self {
            Self::All => LucideIcon::Search,
            Self::Connection => LucideIcon::Server,
            Self::Database => LucideIcon::Database,
            Self::Schema => LucideIcon::Layers,
            Self::Table => LucideIcon::Table2,
        }
    }
}

/// Structured identifier encoded into every `TreeItem.id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavNodeKey {
    Connection(Uuid),
    Database {
        conn_id: Uuid,
        db: String,
    },
    Schema {
        conn_id: Uuid,
        db: String,
        schema: String,
    },
    Folder {
        conn_id: Uuid,
        db: String,
        schema: Option<String>,
        kind: FolderKind,
    },
    Table {
        conn_id: Uuid,
        db: String,
        schema: Option<String>,
        table: String,
    },
    View {
        conn_id: Uuid,
        db: String,
        schema: Option<String>,
        name: String,
    },
    Routine {
        conn_id: Uuid,
        db: String,
        schema: Option<String>,
        name: String,
    },
    Trigger {
        conn_id: Uuid,
        db: String,
        schema: Option<String>,
        name: String,
    },
    Event {
        conn_id: Uuid,
        db: String,
        schema: Option<String>,
        name: String,
    },
    Sequence {
        conn_id: Uuid,
        db: String,
        schema: Option<String>,
        name: String,
    },
    Info(String),
}

const SEP: char = '\x1f';

fn encode_opt_schema(schema: &Option<String>) -> &str {
    schema.as_deref().unwrap_or("")
}

fn decode_opt_schema(raw: &str) -> Option<String> {
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_owned())
    }
}

impl NavNodeKey {
    pub fn encode(&self) -> SharedString {
        match self {
            Self::Connection(id) => format!("conn{SEP}{id}").into(),
            Self::Database { conn_id, db } => format!("db{SEP}{conn_id}{SEP}{db}").into(),
            Self::Schema {
                conn_id,
                db,
                schema,
            } => format!("schema{SEP}{conn_id}{SEP}{db}{SEP}{schema}").into(),
            Self::Folder {
                conn_id,
                db,
                schema,
                kind,
            } => format!(
                "folder{SEP}{conn_id}{SEP}{db}{SEP}{}{SEP}{}",
                encode_opt_schema(schema),
                kind.as_str()
            )
            .into(),
            Self::Table {
                conn_id,
                db,
                schema,
                table,
            } => format!(
                "table{SEP}{conn_id}{SEP}{db}{SEP}{}{SEP}{table}",
                encode_opt_schema(schema)
            )
            .into(),
            Self::View {
                conn_id,
                db,
                schema,
                name,
            } => format!(
                "view{SEP}{conn_id}{SEP}{db}{SEP}{}{SEP}{name}",
                encode_opt_schema(schema)
            )
            .into(),
            Self::Routine {
                conn_id,
                db,
                schema,
                name,
            } => format!(
                "routine{SEP}{conn_id}{SEP}{db}{SEP}{}{SEP}{name}",
                encode_opt_schema(schema)
            )
            .into(),
            Self::Trigger {
                conn_id,
                db,
                schema,
                name,
            } => format!(
                "trigger{SEP}{conn_id}{SEP}{db}{SEP}{}{SEP}{name}",
                encode_opt_schema(schema)
            )
            .into(),
            Self::Event {
                conn_id,
                db,
                schema,
                name,
            } => format!(
                "event{SEP}{conn_id}{SEP}{db}{SEP}{}{SEP}{name}",
                encode_opt_schema(schema)
            )
            .into(),
            Self::Sequence {
                conn_id,
                db,
                schema,
                name,
            } => format!(
                "seq{SEP}{conn_id}{SEP}{db}{SEP}{}{SEP}{name}",
                encode_opt_schema(schema)
            )
            .into(),
            Self::Info(tag) => format!("info{SEP}{tag}").into(),
        }
    }

    pub fn decode(raw: &str) -> Option<Self> {
        let parts: Vec<&str> = raw.split(SEP).collect();
        match parts.as_slice() {
            ["conn", id] => Some(Self::Connection(Uuid::parse_str(id).ok()?)),
            ["db", id, db] => Some(Self::Database {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
            }),
            ["schema", id, db, schema] => Some(Self::Schema {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
                schema: (*schema).to_owned(),
            }),
            ["folder", id, db, schema, kind] => Some(Self::Folder {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
                schema: decode_opt_schema(schema),
                kind: FolderKind::parse(kind)?,
            }),
            ["table", id, db, schema, table] => Some(Self::Table {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
                schema: decode_opt_schema(schema),
                table: (*table).to_owned(),
            }),
            ["view", id, db, schema, name] => Some(Self::View {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
                schema: decode_opt_schema(schema),
                name: (*name).to_owned(),
            }),
            ["routine", id, db, schema, name] => Some(Self::Routine {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
                schema: decode_opt_schema(schema),
                name: (*name).to_owned(),
            }),
            ["trigger", id, db, schema, name] => Some(Self::Trigger {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
                schema: decode_opt_schema(schema),
                name: (*name).to_owned(),
            }),
            ["event", id, db, schema, name] => Some(Self::Event {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
                schema: decode_opt_schema(schema),
                name: (*name).to_owned(),
            }),
            ["seq", id, db, schema, name] => Some(Self::Sequence {
                conn_id: Uuid::parse_str(id).ok()?,
                db: (*db).to_owned(),
                schema: decode_opt_schema(schema),
                name: (*name).to_owned(),
            }),
            ["info", tag] => Some(Self::Info((*tag).to_owned())),
            _ => None,
        }
    }

    pub fn connection_id(&self) -> Option<Uuid> {
        match self {
            Self::Connection(id)
            | Self::Database { conn_id: id, .. }
            | Self::Schema { conn_id: id, .. }
            | Self::Folder { conn_id: id, .. }
            | Self::Table { conn_id: id, .. }
            | Self::View { conn_id: id, .. }
            | Self::Routine { conn_id: id, .. }
            | Self::Trigger { conn_id: id, .. }
            | Self::Event { conn_id: id, .. }
            | Self::Sequence { conn_id: id, .. } => Some(*id),
            Self::Info(_) => None,
        }
    }
}

#[derive(Default)]
struct ObjectCache {
    tables: Option<Vec<TableInfo>>,
    views: Option<Vec<ViewInfo>>,
    routines: Option<Vec<RoutineInfo>>,
    triggers: Option<Vec<TriggerInfo>>,
    events: Option<Vec<EventInfo>>,
    sequences: Option<Vec<SequenceInfo>>,
}

#[derive(Default)]
struct DatabaseCache {
    /// MySQL/MariaDB stores objects directly on the database.
    objects: ObjectCache,
    /// PostgreSQL loads schemas lazily per database.
    schemas: Option<Vec<String>>,
    schema_caches: HashMap<String, ObjectCache>,
}

impl DatabaseCache {
    fn objects_for(&self, schema: Option<&str>) -> Option<&ObjectCache> {
        match schema {
            Some(s) => self.schema_caches.get(s),
            None => Some(&self.objects),
        }
    }

    fn objects_for_mut(&mut self, schema: Option<&str>) -> &mut ObjectCache {
        match schema {
            Some(s) => self.schema_caches.entry(s.to_owned()).or_default(),
            None => &mut self.objects,
        }
    }
}

#[derive(Default)]
struct ConnectionTreeCache {
    databases: Option<Vec<DatabaseInfo>>,
    db_caches: HashMap<String, DatabaseCache>,
}

/// Dockable Left Sidebar panel displaying connections and lazily loaded database objects.
pub struct NavigatorPanel {
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
    filter_input: Entity<InputState>,
    filter_text: String,
    filter_scope: NavFilterScope,
    filter_exact: bool,
    tree_state: Entity<TreeState>,
    expanded_ids: HashSet<String>,
    loading_ids: HashSet<String>,
    error_by_node: HashMap<String, String>,
    cache: HashMap<Uuid, ConnectionTreeCache>,
    table_sizes: HashMap<String, SharedString>,
    active_table: Option<(Uuid, String, String)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for NavigatorPanel {}

impl Focusable for NavigatorPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for NavigatorPanel {
    fn panel_name(&self) -> &'static str {
        "rbeaver-navigator"
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for NavigatorPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some("Connections".into())
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::Database).small())
            .child(Label::new("Connections").font_semibold().text_sm())
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl NavigatorPanel {
    pub fn new(
        app_state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter connections, schemas, tables...")
        });
        let tree_state = cx.new(|cx| TreeState::new(cx));

        let mut subscriptions = Vec::new();

        subscriptions.push(cx.subscribe(&filter_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_text = input.read(cx).value().to_string();
                this.rebuild_tree(cx);
            }
        }));

        subscriptions.push(cx.subscribe(&tree_state, |this, _, event: &TreeEvent, cx| {
            match event {
                TreeEvent::Expanded(id) => this.handle_expand(id.to_string(), cx),
                TreeEvent::Collapsed(id) => {
                    this.expanded_ids.remove(id.as_ref());
                    cx.notify();
                }
            }
        }));

        subscriptions.push(
            cx.subscribe(&app_state, |this, _, event: &AppStateEvent, cx| {
                match event {
                    AppStateEvent::ConnectionsChanged | AppStateEvent::ActiveSelectionChanged => {
                        this.rebuild_tree(cx);
                    }
                    AppStateEvent::SessionConnected {
                        connection_id,
                        databases,
                    } => {
                        let conn_key = NavNodeKey::Connection(*connection_id).encode().to_string();
                        this.loading_ids.remove(&conn_key);
                        this.error_by_node.remove(&conn_key);
                        this.expanded_ids.insert(conn_key);
                        let entry = this.cache.entry(*connection_id).or_default();
                        entry.databases = Some(databases.clone());
                        this.rebuild_tree(cx);
                    }
                    AppStateEvent::SessionDisconnected(conn_id) => {
                        let conn_key = NavNodeKey::Connection(*conn_id).encode().to_string();
                        this.expanded_ids.remove(&conn_key);
                        this.loading_ids.retain(|k| {
                            NavNodeKey::decode(k).and_then(|n| n.connection_id()) != Some(*conn_id)
                        });
                        this.error_by_node.retain(|k, _| {
                            NavNodeKey::decode(k).and_then(|n| n.connection_id()) != Some(*conn_id)
                        });
                        this.table_sizes.retain(|k, _| {
                            NavNodeKey::decode(k).and_then(|n| n.connection_id()) != Some(*conn_id)
                        });
                        if this.active_table.as_ref().is_some_and(|(id, _, _)| id == conn_id) {
                            this.active_table = None;
                        }
                        this.cache.remove(conn_id);
                        this.rebuild_tree(cx);
                    }
                    AppStateEvent::SessionError {
                        connection_id,
                        message,
                    } => {
                        let conn_key = NavNodeKey::Connection(*connection_id).encode().to_string();
                        this.loading_ids.remove(&conn_key);
                        this.error_by_node.insert(conn_key, message.clone());
                        this.rebuild_tree(cx);
                    }
                    AppStateEvent::OpenObjectViewer {
                        connection_id,
                        database,
                        schema: _,
                        object_name: Some(table),
                    } => {
                        this.active_table = Some((*connection_id, database.clone(), table.clone()));
                        cx.notify();
                    }
                    _ => {}
                }
            }),
        );

        let mut panel = Self {
            app_state,
            focus_handle,
            filter_input,
            filter_text: String::new(),
            filter_scope: NavFilterScope::All,
            filter_exact: false,
            tree_state,
            expanded_ids: HashSet::new(),
            loading_ids: HashSet::new(),
            error_by_node: HashMap::new(),
            cache: HashMap::new(),
            table_sizes: HashMap::new(),
            active_table: None,
            _subscriptions: subscriptions,
        };
        panel.rebuild_tree(cx);
        panel
    }

    fn handle_expand(&mut self, node_id: String, cx: &mut Context<Self>) {
        self.expanded_ids.insert(node_id.clone());
        let Some(key) = NavNodeKey::decode(&node_id) else {
            return;
        };

        match key {
            NavNodeKey::Connection(conn_id) => {
                let is_connected = self.app_state.read(cx).is_connected(conn_id);
                if !is_connected {
                    self.loading_ids.insert(node_id);
                    self.error_by_node.remove(&NavNodeKey::Connection(conn_id).encode().to_string());
                    self.rebuild_tree(cx);
                    self.app_state.update(cx, |state, cx| {
                        state.connect(conn_id, cx);
                    });
                } else if self
                    .cache
                    .get(&conn_id)
                    .and_then(|c| c.databases.as_ref())
                    .is_none()
                {
                    self.refresh_databases(conn_id, cx);
                }
            }
            NavNodeKey::Database { conn_id, db } => {
                let engine = self
                    .app_state
                    .read(cx)
                    .find_connection(conn_id)
                    .map(|c| c.engine);
                if engine == Some(EngineKind::PostgreSql) {
                    let schemas_loaded = self
                        .cache
                        .get(&conn_id)
                        .and_then(|c| c.db_caches.get(&db))
                        .is_some_and(|dc| dc.schemas.is_some());
                    if !schemas_loaded && !self.loading_ids.contains(&node_id) {
                        self.load_schemas(conn_id, db, cx);
                    } else {
                        self.rebuild_tree(cx);
                    }
                } else {
                    // MySQL/MariaDB subfolders are static structural nodes; lazy load happens on folder expand.
                    self.rebuild_tree(cx);
                }
            }
            NavNodeKey::Schema { .. } => {
                // Subfolders under a PostgreSQL schema are static structural nodes.
                self.rebuild_tree(cx);
            }
            NavNodeKey::Folder {
                conn_id,
                db,
                schema,
                kind,
            } => {
                let already_loaded = self
                    .cache
                    .get(&conn_id)
                    .and_then(|c| c.db_caches.get(&db))
                    .and_then(|dc| dc.objects_for(schema.as_deref()))
                    .is_some_and(|oc| match kind {
                        FolderKind::Tables => oc.tables.is_some(),
                        FolderKind::Views => oc.views.is_some(),
                        FolderKind::Procedures => oc.routines.is_some(),
                        FolderKind::Triggers => oc.triggers.is_some(),
                        FolderKind::Events => oc.events.is_some(),
                        FolderKind::Sequences => oc.sequences.is_some(),
                    });
                if !already_loaded && !self.loading_ids.contains(&node_id) {
                    self.load_folder(conn_id, db, schema, kind, cx);
                }
            }
            _ => {}
        }
    }

    fn refresh_databases(&mut self, conn_id: Uuid, cx: &mut Context<Self>) {
        let node_key = NavNodeKey::Connection(conn_id).encode().to_string();
        self.loading_ids.insert(node_key.clone());
        self.error_by_node.remove(&node_key);
        self.rebuild_tree(cx);

        let app_state = self.app_state.clone();
        let (_cancel, rx) = run_db_op(
            &app_state,
            conn_id,
            "Loading databases...",
            None,
            RetryPolicy::ReconnectAndRetryOnce,
            None,
            move |session, _cancel| async move { session.list_databases().await },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let (result, _elapsed) = rx.await.unwrap_or_else(|_| {
                (
                    Err(rbeaver_core::CoreError::ConnectionFailed(
                        "Background database load was aborted".to_string(),
                    )),
                    std::time::Duration::ZERO,
                )
            });
            let _ = this.update(cx, |panel, cx| {
                panel.loading_ids.remove(&node_key);
                match result {
                    Ok(dbs) => {
                        panel.cache.entry(conn_id).or_default().databases = Some(dbs.clone());
                        panel.app_state.update(cx, |state, cx| {
                            if let Ok(mut cache) = state.catalog_cache.write() {
                                cache.invalidate_connection(conn_id);
                                cache.get_or_create(conn_id).set_databases(dbs.clone());
                            }
                            if let Some(active) = state.sessions.get_mut(&conn_id) {
                                active.databases = dbs;
                            }
                            cx.emit(AppStateEvent::ActiveSelectionChanged);
                            cx.notify();
                        });
                    }
                    Err(err) => {
                        panel.error_by_node.insert(node_key, err.to_string());
                    }
                }
                panel.rebuild_tree(cx);
            });
        })
        .detach();
    }

    fn load_schemas(&mut self, conn_id: Uuid, db: String, cx: &mut Context<Self>) {
        let node_key = NavNodeKey::Database {
            conn_id,
            db: db.clone(),
        }
        .encode()
        .to_string();
        self.loading_ids.insert(node_key.clone());
        self.error_by_node.remove(&node_key);
        self.rebuild_tree(cx);

        let app_state = self.app_state.clone();
        let db_for_task = db.clone();
        let (_cancel, rx) = run_db_op(
            &app_state,
            conn_id,
            "Loading schemas...",
            Some(db.clone()),
            RetryPolicy::ReconnectAndRetryOnce,
            None,
            move |session, _cancel| {
                let d = db_for_task.clone();
                async move { session.list_schemas(&d).await }
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let (result, _) = rx.await.unwrap_or_else(|_| {
                (
                    Err(rbeaver_core::CoreError::ConnectionFailed(
                        "Background schema list load was aborted".to_string(),
                    )),
                    std::time::Duration::ZERO,
                )
            });
            let _ = this.update(cx, |panel, cx| {
                panel.loading_ids.remove(&node_key);
                match result {
                    Ok(schemas) => {
                        panel
                            .cache
                            .entry(conn_id)
                            .or_default()
                            .db_caches
                            .entry(db)
                            .or_default()
                            .schemas = Some(schemas);
                    }
                    Err(err) => {
                        panel.error_by_node.insert(node_key, err.to_string());
                    }
                }
                panel.rebuild_tree(cx);
            });
        })
        .detach();
    }

    fn load_folder(
        &mut self,
        conn_id: Uuid,
        db: String,
        schema: Option<String>,
        kind: FolderKind,
        cx: &mut Context<Self>,
    ) {
        let node_key = NavNodeKey::Folder {
            conn_id,
            db: db.clone(),
            schema: schema.clone(),
            kind,
        }
        .encode()
        .to_string();
        self.loading_ids.insert(node_key.clone());
        self.error_by_node.remove(&node_key);
        self.rebuild_tree(cx);

        let app_state = self.app_state.clone();
        let target_ns = schema.clone().unwrap_or_else(|| db.clone());
        let db_for_task = db.clone();
        let ns_for_task = target_ns.clone();
        match kind {
            FolderKind::Tables => {
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading tables...",
                    Some(db.clone()),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_for_task.clone();
                        let ns = ns_for_task.clone();
                        async move { session.list_tables_in_db(&d, &ns).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (result, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background table list load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_ids.remove(&node_key);
                        match result {
                            Ok(items) => {
                                if let Ok(mut cache) =
                                    panel.app_state.read(cx).catalog_cache.write()
                                {
                                    cache
                                        .get_or_create(conn_id)
                                        .set_tables(&target_ns, items.clone());
                                }
                                for t in &items {
                                    let key = NavNodeKey::Table {
                                        conn_id,
                                        db: db.clone(),
                                        schema: schema.clone(),
                                        table: t.name.clone(),
                                    }
                                    .encode()
                                    .to_string();
                                    if t.data_length.is_some() || t.index_length.is_some() {
                                        let total = t
                                            .data_length
                                            .unwrap_or(0)
                                            .saturating_add(t.index_length.unwrap_or(0));
                                        panel
                                            .table_sizes
                                            .insert(key, format_compact_size(total).into());
                                    } else {
                                        panel.table_sizes.remove(&key);
                                    }
                                }
                                panel
                                    .cache
                                    .entry(conn_id)
                                    .or_default()
                                    .db_caches
                                    .entry(db)
                                    .or_default()
                                    .objects_for_mut(schema.as_deref())
                                    .tables = Some(items);
                            }
                            Err(err) => {
                                panel.error_by_node.insert(node_key, err.to_string());
                            }
                        }
                        panel.rebuild_tree(cx);
                    });
                })
                .detach();
            }
            FolderKind::Views => {
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading views...",
                    Some(db.clone()),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_for_task.clone();
                        let ns = ns_for_task.clone();
                        async move { session.list_views_in_db(&d, &ns).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (result, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background view list load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_ids.remove(&node_key);
                        match result {
                            Ok(items) => {
                                panel
                                    .cache
                                    .entry(conn_id)
                                    .or_default()
                                    .db_caches
                                    .entry(db)
                                    .or_default()
                                    .objects_for_mut(schema.as_deref())
                                    .views = Some(items);
                            }
                            Err(err) => {
                                panel.error_by_node.insert(node_key, err.to_string());
                            }
                        }
                        panel.rebuild_tree(cx);
                    });
                })
                .detach();
            }
            FolderKind::Procedures => {
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading routines...",
                    Some(db.clone()),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_for_task.clone();
                        let ns = ns_for_task.clone();
                        async move { session.list_routines_in_db(&d, &ns).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (result, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background routine list load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_ids.remove(&node_key);
                        match result {
                            Ok(items) => {
                                panel
                                    .cache
                                    .entry(conn_id)
                                    .or_default()
                                    .db_caches
                                    .entry(db)
                                    .or_default()
                                    .objects_for_mut(schema.as_deref())
                                    .routines = Some(items);
                            }
                            Err(err) => {
                                panel.error_by_node.insert(node_key, err.to_string());
                            }
                        }
                        panel.rebuild_tree(cx);
                    });
                })
                .detach();
            }
            FolderKind::Triggers => {
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading triggers...",
                    Some(db.clone()),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_for_task.clone();
                        let ns = ns_for_task.clone();
                        async move { session.list_triggers_in_db(&d, &ns, None).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (result, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background trigger list load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_ids.remove(&node_key);
                        match result {
                            Ok(items) => {
                                panel
                                    .cache
                                    .entry(conn_id)
                                    .or_default()
                                    .db_caches
                                    .entry(db)
                                    .or_default()
                                    .objects_for_mut(schema.as_deref())
                                    .triggers = Some(items);
                            }
                            Err(err) => {
                                panel.error_by_node.insert(node_key, err.to_string());
                            }
                        }
                        panel.rebuild_tree(cx);
                    });
                })
                .detach();
            }
            FolderKind::Events => {
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading events...",
                    Some(db.clone()),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = ns_for_task.clone();
                        async move { session.list_events(&d).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (result, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background event list load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_ids.remove(&node_key);
                        match result {
                            Ok(items) => {
                                panel
                                    .cache
                                    .entry(conn_id)
                                    .or_default()
                                    .db_caches
                                    .entry(db)
                                    .or_default()
                                    .objects_for_mut(schema.as_deref())
                                    .events = Some(items);
                            }
                            Err(err) => {
                                panel.error_by_node.insert(node_key, err.to_string());
                            }
                        }
                        panel.rebuild_tree(cx);
                    });
                })
                .detach();
            }
            FolderKind::Sequences => {
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading sequences...",
                    Some(db.clone()),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_for_task.clone();
                        let ns = ns_for_task.clone();
                        async move { session.list_sequences_in_db(&d, &ns).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (result, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background sequence list load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_ids.remove(&node_key);
                        match result {
                            Ok(items) => {
                                panel
                                    .cache
                                    .entry(conn_id)
                                    .or_default()
                                    .db_caches
                                    .entry(db)
                                    .or_default()
                                    .objects_for_mut(schema.as_deref())
                                    .sequences = Some(items);
                            }
                            Err(err) => {
                                panel.error_by_node.insert(node_key, err.to_string());
                            }
                        }
                        panel.rebuild_tree(cx);
                    });
                })
                .detach();
            }
        }
    }

    fn rebuild_tree(&mut self, cx: &mut Context<Self>) {
        let items = self.build_tree_items(cx);
        self.tree_state.update(cx, |tree, cx| {
            tree.set_items(items, cx);
        });
        cx.notify();
    }

    fn build_tree_items(&self, cx: &App) -> Vec<TreeItem> {
        let state = self.app_state.read(cx);
        let filter = self.filter_text.trim().to_lowercase();
        let has_filter = !filter.is_empty();
        let scope = self.filter_scope;
        let exact = self.filter_exact;

        let mut roots = Vec::new();
        for conn in &state.connections {
            let conn_id = conn.id;
            let conn_key = NavNodeKey::Connection(conn_id).encode();
            let conn_key_str = conn_key.to_string();
            let conn_matches = match scope {
                NavFilterScope::All => {
                    matches_filter_mode(&conn.name, &filter, exact)
                        || matches_filter_mode(&conn.host, &filter, exact)
                        || matches_filter_mode(conn.engine.display_name(), &filter, exact)
                }
                NavFilterScope::Connection => matches_filter_mode(&conn.name, &filter, exact),
                NavFilterScope::Database | NavFilterScope::Schema | NavFilterScope::Table => false,
            };

            let is_loading =
                self.loading_ids.contains(&conn_key_str) || state.is_connecting(conn_id);
            let is_connected = state.is_connected(conn_id);
            let active_db = state
                .sessions
                .get(&conn_id)
                .and_then(|s| s.active_database.as_deref());

            let mut children = Vec::new();
            if is_loading {
                children.push(
                    TreeItem::new(
                        NavNodeKey::Info(format!("loading-conn-{conn_id}")).encode(),
                        "Connecting & loading databases...",
                    )
                    .disabled(true),
                );
            } else if let Some(err) = self.error_by_node.get(&conn_key_str) {
                children.push(
                    TreeItem::new(
                        NavNodeKey::Info(format!("err-conn-{conn_id}")).encode(),
                        format!("Error: {err}"),
                    )
                    .disabled(true),
                );
            } else if is_connected {
                if let Some(dbs) = self.cache.get(&conn_id).and_then(|c| c.databases.as_ref()) {
                    for db in dbs {
                        if let Some(db_item) = self.build_db_item(
                            conn_id,
                            conn.engine,
                            &db.name,
                            active_db == Some(db.name.as_str()),
                            &filter,
                            scope,
                            exact,
                            conn_matches,
                        ) {
                            children.push(db_item);
                        }
                    }
                    if children.is_empty() && !has_filter {
                        children.push(
                            TreeItem::new(
                                NavNodeKey::Info(format!("empty-dbs-{conn_id}")).encode(),
                                "(no databases)",
                            )
                            .disabled(true),
                        );
                    }
                }
            }

            if has_filter && !conn_matches && children.is_empty() {
                continue;
            }

            let expanded = self.expanded_ids.contains(&conn_key_str)
                || (has_filter && !children.is_empty());
            let mut item = TreeItem::new(conn_key, conn.name.clone())
                .folder(true)
                .expanded(expanded);
            if !children.is_empty() {
                item = item.children(children);
            }
            roots.push(item);
        }

        roots
    }

    #[allow(clippy::too_many_arguments)]
    fn build_db_item(
        &self,
        conn_id: Uuid,
        engine: EngineKind,
        db_name: &str,
        _is_active: bool,
        filter: &str,
        scope: NavFilterScope,
        exact: bool,
        parent_matched: bool,
    ) -> Option<TreeItem> {
        let has_filter = !filter.is_empty();
        let db_key = NavNodeKey::Database {
            conn_id,
            db: db_name.to_owned(),
        }
        .encode();
        let db_key_str = db_key.to_string();

        if engine == EngineKind::PostgreSql {
            let db_self_match = match scope {
                NavFilterScope::All | NavFilterScope::Database => {
                    matches_filter_mode(db_name, filter, exact)
                }
                NavFilterScope::Connection | NavFilterScope::Schema | NavFilterScope::Table => {
                    false
                }
            };
            let db_matches = parent_matched || db_self_match;

            let is_loading = self.loading_ids.contains(&db_key_str);
            let mut children = Vec::new();
            let mut any_child_match = false;

            if is_loading {
                children.push(
                    TreeItem::new(
                        NavNodeKey::Info(format!("loading-{db_key_str}")).encode(),
                        "Loading schemas...",
                    )
                    .disabled(true),
                );
            } else if let Some(err) = self.error_by_node.get(&db_key_str) {
                children.push(
                    TreeItem::new(
                        NavNodeKey::Info(format!("err-{db_key_str}")).encode(),
                        format!("Error: {err}"),
                    )
                    .disabled(true),
                );
            } else if let Some(schemas) = self
                .cache
                .get(&conn_id)
                .and_then(|c| c.db_caches.get(db_name))
                .and_then(|dc| dc.schemas.as_ref())
            {
                for schema_name in schemas {
                    let (schema_item, matched) = self.build_schema_item(
                        conn_id,
                        db_name,
                        schema_name,
                        filter,
                        scope,
                        exact,
                        db_matches,
                    );
                    if matched {
                        any_child_match = true;
                    }
                    if !has_filter || db_matches || matched {
                        children.push(schema_item);
                    }
                }
                if children.is_empty() && !has_filter {
                    children.push(
                        TreeItem::new(
                            NavNodeKey::Info(format!("empty-schemas-{db_key_str}")).encode(),
                            "(no schemas)",
                        )
                        .disabled(true),
                    );
                }
            }

            if has_filter && !db_matches && !any_child_match {
                return None;
            }

            let expanded =
                self.expanded_ids.contains(&db_key_str) || (has_filter && any_child_match);
            let mut item = TreeItem::new(db_key, db_name.to_owned())
                .folder(true)
                .expanded(expanded);
            if !children.is_empty() {
                item = item.children(children);
            }
            return Some(item);
        }

        // MySQL / MariaDB: database == schema
        let db_self_match = match scope {
            NavFilterScope::All | NavFilterScope::Database | NavFilterScope::Schema => {
                matches_filter_mode(db_name, filter, exact)
            }
            NavFilterScope::Connection | NavFilterScope::Table => false,
        };
        let db_matches = parent_matched || db_self_match;

        let folders: &[FolderKind] = &[
            FolderKind::Tables,
            FolderKind::Views,
            FolderKind::Procedures,
            FolderKind::Triggers,
            FolderKind::Events,
        ];

        let mut folder_items = Vec::new();
        let mut any_child_match = false;

        for &kind in folders {
            let (folder_item, matched) =
                self.build_folder_item(conn_id, db_name, None, kind, filter, scope, exact, db_matches);
            if matched {
                any_child_match = true;
            }
            let keep_folder = match scope {
                NavFilterScope::Table if has_filter => kind == FolderKind::Tables && matched,
                _ => !has_filter || db_matches || matched,
            };
            if keep_folder {
                folder_items.push(folder_item);
            }
        }

        if has_filter && !db_matches && !any_child_match {
            return None;
        }

        let expanded =
            self.expanded_ids.contains(&db_key_str) || (has_filter && any_child_match);
        Some(
            TreeItem::new(db_key, db_name.to_owned())
                .folder(true)
                .expanded(expanded)
                .children(folder_items),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_schema_item(
        &self,
        conn_id: Uuid,
        db_name: &str,
        schema_name: &str,
        filter: &str,
        scope: NavFilterScope,
        exact: bool,
        parent_matched: bool,
    ) -> (TreeItem, bool) {
        let has_filter = !filter.is_empty();
        let schema_self_match = match scope {
            NavFilterScope::All | NavFilterScope::Schema => {
                matches_filter_mode(schema_name, filter, exact)
            }
            NavFilterScope::Connection | NavFilterScope::Database | NavFilterScope::Table => false,
        };
        let schema_matches = parent_matched || schema_self_match;

        let schema_key = NavNodeKey::Schema {
            conn_id,
            db: db_name.to_owned(),
            schema: schema_name.to_owned(),
        }
        .encode();
        let schema_key_str = schema_key.to_string();

        let folders: &[FolderKind] = &[
            FolderKind::Tables,
            FolderKind::Views,
            FolderKind::Procedures,
            FolderKind::Triggers,
            FolderKind::Sequences,
        ];

        let mut folder_items = Vec::new();
        let mut any_child_match = false;

        for &kind in folders {
            let (folder_item, matched) = self.build_folder_item(
                conn_id,
                db_name,
                Some(schema_name),
                kind,
                filter,
                scope,
                exact,
                schema_matches,
            );
            if matched {
                any_child_match = true;
            }
            let keep_folder = match scope {
                NavFilterScope::Table if has_filter => kind == FolderKind::Tables && matched,
                _ => !has_filter || schema_matches || matched,
            };
            if keep_folder {
                folder_items.push(folder_item);
            }
        }

        let expanded =
            self.expanded_ids.contains(&schema_key_str) || (has_filter && any_child_match);
        let item = TreeItem::new(schema_key, schema_name.to_owned())
            .folder(true)
            .expanded(expanded)
            .children(folder_items);
        (item, schema_self_match || any_child_match)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_folder_item(
        &self,
        conn_id: Uuid,
        db_name: &str,
        schema_name: Option<&str>,
        kind: FolderKind,
        filter: &str,
        scope: NavFilterScope,
        exact: bool,
        parent_matched: bool,
    ) -> (TreeItem, bool) {
        let has_filter = !filter.is_empty();
        let folder_key = NavNodeKey::Folder {
            conn_id,
            db: db_name.to_owned(),
            schema: schema_name.map(str::to_owned),
            kind,
        }
        .encode();
        let folder_key_str = folder_key.to_string();
        let is_loading = self.loading_ids.contains(&folder_key_str);

        let mut children = Vec::new();
        let mut any_match = false;
        let mut count_suffix = String::new();

        if is_loading {
            children.push(
                TreeItem::new(
                    NavNodeKey::Info(format!("loading-{folder_key_str}")).encode(),
                    "Loading...",
                )
                .disabled(true),
            );
        } else if let Some(err) = self.error_by_node.get(&folder_key_str) {
            children.push(
                TreeItem::new(
                    NavNodeKey::Info(format!("err-{folder_key_str}")).encode(),
                    format!("Error: {err}"),
                )
                .disabled(true),
            );
        } else if let Some(oc) = self
            .cache
            .get(&conn_id)
            .and_then(|c| c.db_caches.get(db_name))
            .and_then(|dc| dc.objects_for(schema_name))
        {
            let schema_opt = schema_name.map(str::to_owned);
            let match_non_table = scope == NavFilterScope::All;
            match kind {
                FolderKind::Tables => {
                    if let Some(tables) = &oc.tables {
                        count_suffix = format!(" ({})", tables.len());
                        for t in tables {
                            let is_match = (scope == NavFilterScope::All
                                || scope == NavFilterScope::Table)
                                && matches_filter_mode(&t.name, filter, exact);
                            if !has_filter || parent_matched || is_match {
                                if has_filter && is_match {
                                    any_match = true;
                                }
                                children.push(self.build_table_item(
                                    conn_id,
                                    db_name,
                                    schema_opt.as_deref(),
                                    &t.name,
                                ));
                            }
                        }
                    }
                }
                FolderKind::Views => {
                    if let Some(views) = &oc.views {
                        count_suffix = format!(" ({})", views.len());
                        for v in views {
                            let is_match =
                                match_non_table && matches_filter_mode(&v.name, filter, exact);
                            if !has_filter || parent_matched || is_match {
                                if has_filter && is_match {
                                    any_match = true;
                                }
                                children.push(TreeItem::new(
                                    NavNodeKey::View {
                                        conn_id,
                                        db: db_name.to_owned(),
                                        schema: schema_opt.clone(),
                                        name: v.name.clone(),
                                    }
                                    .encode(),
                                    v.name.clone(),
                                ));
                            }
                        }
                    }
                }
                FolderKind::Procedures => {
                    if let Some(routines) = &oc.routines {
                        count_suffix = format!(" ({})", routines.len());
                        for r in routines {
                            let is_match =
                                match_non_table && matches_filter_mode(&r.name, filter, exact);
                            if !has_filter || parent_matched || is_match {
                                if has_filter && is_match {
                                    any_match = true;
                                }
                                children.push(TreeItem::new(
                                    NavNodeKey::Routine {
                                        conn_id,
                                        db: db_name.to_owned(),
                                        schema: schema_opt.clone(),
                                        name: r.name.clone(),
                                    }
                                    .encode(),
                                    r.name.clone(),
                                ));
                            }
                        }
                    }
                }
                FolderKind::Triggers => {
                    if let Some(triggers) = &oc.triggers {
                        count_suffix = format!(" ({})", triggers.len());
                        for tr in triggers {
                            let is_match =
                                match_non_table && matches_filter_mode(&tr.name, filter, exact);
                            if !has_filter || parent_matched || is_match {
                                if has_filter && is_match {
                                    any_match = true;
                                }
                                children.push(TreeItem::new(
                                    NavNodeKey::Trigger {
                                        conn_id,
                                        db: db_name.to_owned(),
                                        schema: schema_opt.clone(),
                                        name: tr.name.clone(),
                                    }
                                    .encode(),
                                    tr.name.clone(),
                                ));
                            }
                        }
                    }
                }
                FolderKind::Events => {
                    if let Some(events) = &oc.events {
                        count_suffix = format!(" ({})", events.len());
                        for ev in events {
                            let is_match =
                                match_non_table && matches_filter_mode(&ev.name, filter, exact);
                            if !has_filter || parent_matched || is_match {
                                if has_filter && is_match {
                                    any_match = true;
                                }
                                children.push(TreeItem::new(
                                    NavNodeKey::Event {
                                        conn_id,
                                        db: db_name.to_owned(),
                                        schema: schema_opt.clone(),
                                        name: ev.name.clone(),
                                    }
                                    .encode(),
                                    ev.name.clone(),
                                ));
                            }
                        }
                    }
                }
                FolderKind::Sequences => {
                    if let Some(seqs) = &oc.sequences {
                        count_suffix = format!(" ({})", seqs.len());
                        for s in seqs {
                            let is_match =
                                match_non_table && matches_filter_mode(&s.name, filter, exact);
                            if !has_filter || parent_matched || is_match {
                                if has_filter && is_match {
                                    any_match = true;
                                }
                                children.push(TreeItem::new(
                                    NavNodeKey::Sequence {
                                        conn_id,
                                        db: db_name.to_owned(),
                                        schema: schema_opt.clone(),
                                        name: s.name.clone(),
                                    }
                                    .encode(),
                                    s.name.clone(),
                                ));
                            }
                        }
                    }
                }
            }
        }

        let expanded =
            self.expanded_ids.contains(&folder_key_str) || (has_filter && any_match);
        let label = format!("{}{}", kind.label(), count_suffix);
        let mut item = TreeItem::new(folder_key, label)
            .folder(true)
            .expanded(expanded);
        if !children.is_empty() {
            item = item.children(children);
        }
        (item, any_match)
    }

    fn build_table_item(
        &self,
        conn_id: Uuid,
        db_name: &str,
        schema_name: Option<&str>,
        table_name: &str,
    ) -> TreeItem {
        let table_key = NavNodeKey::Table {
            conn_id,
            db: db_name.to_owned(),
            schema: schema_name.map(str::to_owned),
            table: table_name.to_owned(),
        }
        .encode();
        // Leaf node: no Columns/Indexes dropdowns under tables in the sidebar.
        // Single-clicking opens the table detail panel directly on the Data tab.
        TreeItem::new(table_key, table_name.to_owned())
    }

    fn build_context_menu(
        &self,
        entry: &TreeEntry,
        menu: PopupMenu,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let Some(key) = NavNodeKey::decode(entry.item().id.as_ref()) else {
            return menu;
        };
        let app_state = self.app_state.clone();
        let panel_entity = cx.entity().clone();

        match key {
            NavNodeKey::Connection(conn_id) => {
                let is_connected = app_state.read(cx).is_connected(conn_id);
                let conn_cfg = app_state.read(cx).find_connection(conn_id).cloned();

                let mut m = menu;
                if is_connected {
                    let st = app_state.clone();
                    m = m.item(
                        PopupMenuItem::new("Disconnect")
                            .icon(Icon::new(LucideIcon::Unplug).small())
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| s.request_disconnect(conn_id, cx));
                            }),
                    );
                } else {
                    let st = app_state.clone();
                    m = m.item(
                        PopupMenuItem::new("Connect")
                            .icon(Icon::new(LucideIcon::Plug).small())
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| s.connect(conn_id, cx));
                            }),
                    );
                }

                {
                    let st = app_state.clone();
                    m = m.item(
                        PopupMenuItem::new("New SQL Script")
                            .icon(Icon::new(LucideIcon::Terminal).small())
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| {
                                    s.request_open_sql_editor(Some(conn_id), None, cx);
                                });
                            }),
                    );
                }

                if is_connected {
                    let panel = panel_entity.clone();
                    m = m.item(
                        PopupMenuItem::new("Refresh Databases")
                            .icon(Icon::new(LucideIcon::RefreshCw).small())
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |p, cx| p.refresh_databases(conn_id, cx));
                            }),
                    );
                }

                m = m.separator();

                if let Some(cfg) = conn_cfg {
                    let st_edit = app_state.clone();
                    let cfg_edit = cfg.clone();
                    m = m.item(
                        PopupMenuItem::new("Edit Connection...")
                            .icon(Icon::new(LucideIcon::Pencil).small())
                            .on_click(move |_, _, cx| {
                                st_edit.update(cx, |s, cx| {
                                    s.request_open_connection_dialog(
                                        ConnectionDialogMode::Edit(cfg_edit.clone()),
                                        cx,
                                    );
                                });
                            }),
                    );

                    let st_dup = app_state.clone();
                    m = m.item(
                        PopupMenuItem::new("Duplicate")
                            .icon(Icon::new(LucideIcon::Copy).small())
                            .on_click(move |_, _, cx| {
                                st_dup.update(cx, |s, cx| {
                                    s.request_open_connection_dialog(
                                        ConnectionDialogMode::Duplicate(cfg.clone()),
                                        cx,
                                    );
                                });
                            }),
                    );
                }

                m = m.separator();
                let st_del = app_state.clone();
                m.item(
                    PopupMenuItem::new("Delete Connection")
                        .icon(Icon::new(LucideIcon::X).small())
                        .danger()
                        .on_click(move |_, _, cx| {
                            st_del.update(cx, |s, cx| s.request_delete_connection(conn_id, cx));
                        }),
                )
            }
            NavNodeKey::Database { conn_id, db } => {
                let st1 = app_state.clone();
                let db1 = db.clone();
                let st2 = app_state.clone();
                let db2 = db.clone();
                let st3 = app_state.clone();
                let db3 = db.clone();
                let panel = panel_entity.clone();
                let db4 = db.clone();

                menu.item(
                    PopupMenuItem::new("Set Active")
                        .icon(Icon::new(LucideIcon::Check).small())
                        .on_click(move |_, _, cx| {
                            st1.update(cx, |s, cx| {
                                s.set_active_connection(Some(conn_id), cx);
                                s.set_active_database(conn_id, db1.clone(), cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("New SQL Script")
                        .icon(Icon::new(LucideIcon::Terminal).small())
                        .on_click(move |_, _, cx| {
                            st2.update(cx, |s, cx| {
                                s.request_open_sql_editor(Some(conn_id), Some(db2.clone()), cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open Object Viewer")
                        .icon(Icon::new(LucideIcon::Layers).small())
                        .on_click(move |_, _, cx| {
                            st3.update(cx, |s, cx| {
                                s.request_open_object_viewer(conn_id, db3.clone(), None, None, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Refresh")
                        .icon(Icon::new(LucideIcon::RefreshCw).small())
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |p, cx| {
                                if let Some(cc) = p.cache.get_mut(&conn_id) {
                                    cc.db_caches.remove(&db4);
                                }
                                p.app_state
                                    .read(cx)
                                    .invalidate_database_cache(conn_id, &db4);
                                p.load_folder(conn_id, db4.clone(), None, FolderKind::Tables, cx);
                            });
                        }),
                )
            }
            NavNodeKey::Schema {
                conn_id,
                db,
                schema,
            } => {
                let st1 = app_state.clone();
                let db1 = db.clone();
                let schema1 = schema.clone();
                let st2 = app_state.clone();
                let db2 = db.clone();
                let panel = panel_entity.clone();
                let db3 = db.clone();
                let schema3 = schema.clone();

                menu.item(
                    PopupMenuItem::new("New SQL Script")
                        .icon(Icon::new(LucideIcon::Terminal).small())
                        .on_click(move |_, _, cx| {
                            st2.update(cx, |s, cx| {
                                s.request_open_sql_editor(Some(conn_id), Some(db2.clone()), cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open Object Viewer")
                        .icon(Icon::new(LucideIcon::Layers).small())
                        .on_click(move |_, _, cx| {
                            st1.update(cx, |s, cx| {
                                s.request_open_object_viewer(
                                    conn_id,
                                    db1.clone(),
                                    Some(schema1.clone()),
                                    None,
                                    cx,
                                );
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Refresh")
                        .icon(Icon::new(LucideIcon::RefreshCw).small())
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |p, cx| {
                                if let Some(cc) = p.cache.get_mut(&conn_id)
                                    && let Some(dc) = cc.db_caches.get_mut(&db3)
                                {
                                    dc.schema_caches.remove(&schema3);
                                }
                                p.app_state
                                    .read(cx)
                                    .invalidate_database_cache(conn_id, &schema3);
                                p.load_folder(
                                    conn_id,
                                    db3.clone(),
                                    Some(schema3.clone()),
                                    FolderKind::Tables,
                                    cx,
                                );
                            });
                        }),
                )
            }
            NavNodeKey::Folder {
                conn_id,
                db,
                schema,
                kind,
            } => {
                let panel = panel_entity.clone();
                menu.item(
                    PopupMenuItem::new("Refresh")
                        .icon(Icon::new(LucideIcon::RefreshCw).small())
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |p, cx| {
                                p.load_folder(conn_id, db.clone(), schema.clone(), kind, cx);
                            });
                        }),
                )
            }
            NavNodeKey::Table {
                conn_id,
                db,
                schema,
                table,
            } => {
                let target_ns = schema.clone().unwrap_or_else(|| db.clone());
                let st1 = app_state.clone();
                let db1 = db.clone();
                let schema1 = schema.clone();
                let tbl1 = table.clone();
                let st2 = app_state.clone();
                let db2 = db.clone();
                let panel = panel_entity.clone();
                let db3 = db.clone();
                let schema3 = schema.clone();
                let ns3 = target_ns;
                let tbl3 = table.clone();

                menu.item(
                    PopupMenuItem::new("Open Data")
                        .icon(Icon::new(LucideIcon::Table2).small())
                        .on_click(move |_, _, cx| {
                            st1.update(cx, |s, cx| {
                                s.request_open_object_viewer(
                                    conn_id,
                                    db1.clone(),
                                    schema1.clone(),
                                    Some(tbl1.clone()),
                                    cx,
                                );
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("New SQL Script")
                        .icon(Icon::new(LucideIcon::Terminal).small())
                        .on_click(move |_, _, cx| {
                            st2.update(cx, |s, cx| {
                                s.request_open_sql_editor(Some(conn_id), Some(db2.clone()), cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Refresh Tables")
                        .icon(Icon::new(LucideIcon::RefreshCw).small())
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |p, cx| {
                                if let Ok(mut cache) = p.app_state.read(cx).catalog_cache.write() {
                                    cache.invalidate_table(conn_id, &ns3, &tbl3);
                                }
                                p.load_folder(
                                    conn_id,
                                    db3.clone(),
                                    schema3.clone(),
                                    FolderKind::Tables,
                                    cx,
                                );
                            });
                        }),
                )
            }
            _ => menu,
        }
    }
}

impl Render for NavigatorPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let sidebar_bg = theme.sidebar;

        let app_state = self.app_state.clone();
        let panel_entity = cx.entity().clone();
        let panel_for_rows = cx.entity().clone();
        let panel_for_scope = cx.entity().clone();
        let current_scope = self.filter_scope;
        let current_exact = self.filter_exact;
        let scope_label = if current_exact {
            format!("{} =", current_scope.short_label())
        } else {
            current_scope.short_label().to_string()
        };
        let has_connections = !self.app_state.read(cx).connections.is_empty();

        v_flex()
            .size_full()
            .bg(sidebar_bg)
            // Sidebar quick-filter + scope dropdown + actions bar
            .child(
                h_flex()
                    .gap(px(4.0))
                    .p(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.filter_input)
                                .xsmall()
                                .cleanable(true)
                                .prefix(Icon::new(LucideIcon::Search).xsmall().text_color(muted)),
                        ),
                    )
                    .child(
                        Button::new("nav-filter-scope")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(current_scope.icon()).xsmall())
                            .label(scope_label)
                            .tooltip("Filter scope & exact match")
                            .dropdown_menu(move |mut menu: PopupMenu, _window, _cx| {
                                for scope in NavFilterScope::ALL {
                                    let p = panel_for_scope.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(scope.label())
                                            .icon(Icon::new(scope.icon()).small())
                                            .checked(current_scope == scope)
                                            .on_click(move |_, _, cx| {
                                                p.update(cx, |panel, cx| {
                                                    panel.filter_scope = scope;
                                                    panel.rebuild_tree(cx);
                                                });
                                            }),
                                    );
                                }
                                let p_exact = panel_for_scope.clone();
                                menu.separator().item(
                                    PopupMenuItem::new("Exact match")
                                        .checked(current_exact)
                                        .on_click(move |_, _, cx| {
                                            p_exact.update(cx, |panel, cx| {
                                                panel.filter_exact = !panel.filter_exact;
                                                panel.rebuild_tree(cx);
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(
                        Button::new("nav-new-conn")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(LucideIcon::Plus).small())
                            .tooltip("New Connection")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.app_state.update(cx, |s, cx| {
                                    s.request_open_connection_dialog(
                                        ConnectionDialogMode::Create,
                                        cx,
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("nav-refresh")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(LucideIcon::RefreshCw).small())
                            .tooltip("Reload Saved Connections")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.app_state.update(cx, |s, cx| s.load_connections(cx));
                            })),
                    ),
            )
            // Virtualized Tree or empty state
            .child(if !has_connections {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p(px(16.0))
                    .gap(px(8.0))
                    .child(Icon::new(LucideIcon::Database).large().text_color(muted))
                    .child(Label::new("No connections yet").text_sm().font_semibold())
                    .child(
                        Label::new("Add a MySQL, MariaDB, or PostgreSQL connection to start exploring.")
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        Button::new("nav-empty-add")
                            .primary()
                            .small()
                            .icon(Icon::new(LucideIcon::Plus).small())
                            .label("New Connection")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.app_state.update(cx, |s, cx| {
                                    s.request_open_connection_dialog(
                                        ConnectionDialogMode::Create,
                                        cx,
                                    );
                                });
                            })),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .child(
                        Tree::new(&self.tree_state, move |ix, entry, selected, _window, cx| {
                            let panel_ref = panel_for_rows.read(cx);
                            render_tree_row(
                                ix,
                                entry,
                                selected,
                                &app_state,
                                &panel_ref.table_sizes,
                                panel_ref.active_table.as_ref(),
                                cx,
                            )
                        })
                        .context_menu(move |_ix, entry, menu, _window, cx| {
                            panel_entity.update(cx, |panel, cx| {
                                panel.build_context_menu(entry, menu, cx)
                            })
                        }),
                    )
                    .into_any_element()
            })
    }
}

fn render_tree_row(
    ix: usize,
    entry: &TreeEntry,
    selected: bool,
    app_state: &Entity<AppState>,
    table_sizes: &HashMap<String, SharedString>,
    active_table: Option<&(Uuid, String, String)>,
    cx: &App,
) -> ListItem {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let indent = px((entry.depth() as f32) * 14.0 + 6.0);
    let item_id = entry.item().id.as_ref();
    let key = NavNodeKey::decode(item_id);

    let is_active_table = matches!(
        (&key, active_table),
        (
            Some(NavNodeKey::Table {
                conn_id,
                db,
                schema,
                table,
            }),
            Some((act_conn, act_ns, act_tbl)),
        ) if conn_id == act_conn && schema.as_deref().unwrap_or(db.as_str()) == act_ns.as_str() && table == act_tbl
    );

    let chevron = if entry.is_folder() {
        let icon = if entry.is_expanded() {
            LucideIcon::ChevronDown
        } else {
            LucideIcon::ChevronRight
        };
        Icon::new(icon).xsmall().text_color(muted).into_any_element()
    } else {
        div().w(px(12.0)).into_any_element()
    };

    let state = app_state.read(cx);

    let row_content: AnyElement = match &key {
        Some(NavNodeKey::Connection(conn_id)) => {
            let conn_id = *conn_id;
            let conn = state.find_connection(conn_id);
            let is_connected = state.is_connected(conn_id);
            let is_connecting = state.is_connecting(conn_id);
            let env_color = conn
                .map(|c| env_tag_color(c.env_tag, theme.is_dark()))
                .unwrap_or_else(|| muted);
            let engine_badge = conn.map(|c| engine_short_badge(c.engine)).unwrap_or("DB");
            let has_ssh = conn.is_some_and(|c| c.ssh_tunnel.is_some());
            let read_only = conn.is_some_and(|c| c.read_only);

            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .size(px(7.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(if is_connected {
                            UiTokens::ok_green(theme)
                        } else if is_connecting {
                            UiTokens::warn_amber(theme)
                        } else {
                            env_color.opacity(0.45)
                        }),
                )
                .child(Icon::new(LucideIcon::Server).xsmall().text_color(env_color))
                .child(
                    Label::new(entry.item().label.clone())
                        .text_sm()
                        .font_semibold()
                        .truncate(),
                )
                .child(
                    div()
                        .ml_auto()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .flex_shrink_0()
                        .when(has_ssh, |d| {
                            d.child(Icon::new(LucideIcon::KeyRound).xsmall().text_color(muted))
                        })
                        .when(read_only, |d| {
                            d.child(Icon::new(LucideIcon::Lock).xsmall().text_color(muted))
                        })
                        .child(badge_pill(engine_badge, UiTokens::db_cyan(theme))),
                )
                .into_any_element()
        }
        Some(NavNodeKey::Database { conn_id, db }) => {
            let is_active = state
                .sessions
                .get(conn_id)
                .and_then(|s| s.active_database.as_deref())
                == Some(db.as_str());
            let mut lbl = Label::new(entry.item().label.clone()).text_sm().truncate();
            if is_active {
                lbl = lbl.font_semibold().text_color(theme.foreground);
            }
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(6.0))
                .child(
                    Icon::new(LucideIcon::Database)
                        .xsmall()
                        .text_color(if is_active {
                            UiTokens::db_cyan(theme)
                        } else {
                            UiTokens::db_cyan(theme).opacity(0.72)
                        }),
                )
                .child(lbl)
                .into_any_element()
        }
        Some(NavNodeKey::Schema { .. }) => h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(
                Icon::new(LucideIcon::Layers)
                    .xsmall()
                    .text_color(UiTokens::db_cyan(theme).opacity(0.72)),
            )
            .child(Label::new(entry.item().label.clone()).text_sm().truncate())
            .into_any_element(),
        Some(NavNodeKey::Folder { kind, .. }) => h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(kind.icon()).xsmall().text_color(muted))
            .child(
                Label::new(entry.item().label.clone())
                    .text_xs()
                    .text_color(muted)
                    .truncate(),
            )
            .into_any_element(),
        Some(NavNodeKey::Table { .. }) => {
            let size_label = table_sizes.get(item_id).cloned();
            let highlighted = is_active_table || selected;
            let icon_color = if highlighted {
                UiTokens::accent_blue_text(theme)
            } else {
                UiTokens::muted_dim(theme)
            };
            let size_color = if highlighted {
                UiTokens::accent_blue_text(theme).opacity(0.9)
            } else {
                UiTokens::muted_dim(theme)
            };

            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(6.0))
                .child(Icon::new(LucideIcon::Table2).xsmall().text_color(icon_color))
                .child(
                    Label::new(entry.item().label.clone())
                        .text_sm()
                        .when(is_active_table, |l| l.font_medium().text_color(theme.foreground))
                        .truncate(),
                )
                .children(size_label.map(|sz| {
                    Label::new(sz)
                        .ml_auto()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(size_color)
                }))
                .into_any_element()
        }
        Some(NavNodeKey::View { .. }) => h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::Eye).xsmall().text_color(muted))
            .child(Label::new(entry.item().label.clone()).text_sm().truncate())
            .into_any_element(),
        Some(NavNodeKey::Routine { .. }) => h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::FileCode).xsmall().text_color(muted))
            .child(Label::new(entry.item().label.clone()).text_sm().truncate())
            .into_any_element(),
        Some(NavNodeKey::Trigger { .. }) => h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::Zap).xsmall().text_color(muted))
            .child(Label::new(entry.item().label.clone()).text_sm().truncate())
            .into_any_element(),
        Some(NavNodeKey::Event { .. }) => h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::Clock).xsmall().text_color(muted))
            .child(Label::new(entry.item().label.clone()).text_sm().truncate())
            .into_any_element(),
        Some(NavNodeKey::Sequence { .. }) => h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::Hash).xsmall().text_color(muted))
            .child(Label::new(entry.item().label.clone()).text_sm().truncate())
            .into_any_element(),
        _ => Label::new(entry.item().label.clone())
            .text_xs()
            .text_color(muted)
            .truncate()
            .into_any_element(),
    };

    let mut item = ListItem::new(ix)
        .h(px(26.0))
        .pl(indent)
        .pr(px(10.0))
        .when(is_active_table, |i| {
            i.bg(UiTokens::accent_blue(theme).opacity(0.16))
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(4.0))
                .child(chevron)
                .child(row_content),
        );

    if let Some(NavNodeKey::Database { conn_id, db }) = key {
        let st = app_state.clone();
        item = item.on_click(move |ev, _, cx| {
            if ev.click_count() >= 2 {
                st.update(cx, |s, cx| {
                    s.request_open_object_viewer(conn_id, db.clone(), None, None, cx);
                });
            }
        });
    } else if let Some(NavNodeKey::Schema {
        conn_id,
        db,
        schema,
    }) = key
    {
        let st = app_state.clone();
        item = item.on_click(move |ev, _, cx| {
            if ev.click_count() >= 2 {
                st.update(cx, |s, cx| {
                    s.request_open_object_viewer(
                        conn_id,
                        db.clone(),
                        Some(schema.clone()),
                        None,
                        cx,
                    );
                });
            }
        });
    } else if let Some(NavNodeKey::Table {
        conn_id,
        db,
        schema,
        table,
    }) = key
    {
        // Single-click opens the table detail panel directly on the Data tab.
        let st = app_state.clone();
        item = item.on_click(move |_, _, cx| {
            st.update(cx, |s, cx| {
                s.request_open_object_viewer(
                    conn_id,
                    db.clone(),
                    schema.clone(),
                    Some(table.clone()),
                    cx,
                );
            });
        });
    }

    item
}

pub fn matches_filter(haystack: &str, needle_lower: &str) -> bool {
    matches_filter_mode(haystack, needle_lower, false)
}

pub fn matches_filter_mode(haystack: &str, needle_lower: &str, exact: bool) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let h = haystack.to_lowercase();
    if exact {
        h == needle_lower
    } else {
        h.contains(needle_lower)
    }
}

#[cfg(test)]
mod tests {
    use super::{FolderKind, NavFilterScope, NavNodeKey, matches_filter, matches_filter_mode};
    use uuid::Uuid;

    #[test]
    fn nav_node_key_roundtrips() {
        let id = Uuid::new_v4();
        let samples = vec![
            NavNodeKey::Connection(id),
            NavNodeKey::Database {
                conn_id: id,
                db: "seeker".into(),
            },
            NavNodeKey::Schema {
                conn_id: id,
                db: "postgres".into(),
                schema: "public".into(),
            },
            NavNodeKey::Folder {
                conn_id: id,
                db: "seeker".into(),
                schema: None,
                kind: FolderKind::Tables,
            },
            NavNodeKey::Folder {
                conn_id: id,
                db: "postgres".into(),
                schema: Some("public".into()),
                kind: FolderKind::Tables,
            },
            NavNodeKey::Table {
                conn_id: id,
                db: "seeker".into(),
                schema: None,
                table: "users".into(),
            },
            NavNodeKey::Table {
                conn_id: id,
                db: "postgres".into(),
                schema: Some("public".into()),
                table: "users".into(),
            },
            NavNodeKey::View {
                conn_id: id,
                db: "seeker".into(),
                schema: None,
                name: "active_users".into(),
            },
        ];

        for key in samples {
            let encoded = key.encode();
            let decoded = NavNodeKey::decode(encoded.as_ref()).expect("should decode");
            assert_eq!(decoded, key);
        }
    }

    #[test]
    fn filter_matching_is_case_insensitive() {
        assert!(matches_filter("resume_revision", ""));
        assert!(matches_filter("resume_revision", "rev"));
        assert!(matches_filter("Users", "user"));
        assert!(!matches_filter("orders", "user"));
    }

    #[test]
    fn filter_matching_supports_exact_mode() {
        assert!(matches_filter_mode("seeker", "seeker", true));
        assert!(matches_filter_mode("Seeker", "seeker", true));
        assert!(!matches_filter_mode("gateway_seeker", "seeker", true));
        assert!(matches_filter_mode("gateway_seeker", "seeker", false));
        assert!(matches_filter_mode("anything", "", true));
    }

    #[test]
    fn filter_scope_labels_are_defined() {
        assert_eq!(NavFilterScope::ALL.len(), 5);
        assert_eq!(NavFilterScope::All.label(), "All");
        assert_eq!(NavFilterScope::Connection.label(), "Connection");
        assert_eq!(NavFilterScope::Database.label(), "Database");
        assert_eq!(NavFilterScope::Schema.label(), "Schema");
        assert_eq!(NavFilterScope::Table.label(), "Table");
    }
}
