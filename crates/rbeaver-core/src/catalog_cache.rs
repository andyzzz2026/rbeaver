//! Per-connection, lazy-populated, memory-bounded LRU metadata catalog cache.
//!
//! Used by the SQL Auto-Suggestion / IntelliSense engine (`rbeaver_core::completion`)
//! and kept in sync with Navigator refreshes and Table Designer DDL mutations.

use std::collections::HashMap;
use std::hash::Hash;
use std::mem::size_of;

use compact_str::CompactString;
use uuid::Uuid;

use crate::metadata::{
    ColumnDefinition, DatabaseInfo, ForeignKeyInfo, RoutineInfo, TableInfo, ViewInfo,
};

/// Default capacity limits for a single connection's metadata LRU cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogLruLimits {
    /// Maximum number of databases/schemas whose table & view lists stay cached simultaneously.
    pub max_databases_cached: usize,
    /// Maximum number of tables whose column & foreign-key metadata stay cached simultaneously.
    pub max_tables_cached: usize,
    /// Maximum number of routines/extension functions cached per database/schema.
    pub max_routines_per_database: usize,
}

impl Default for CatalogLruLimits {
    fn default() -> Self {
        Self {
            max_databases_cached: 64,
            max_tables_cached: 256,
            max_routines_per_database: 500,
        }
    }
}

/// Simple, pure-Rust, memory-bounded LRU map with O(1) lookup and deterministic eviction.
#[derive(Debug, Clone)]
struct BoundedLru<K, V> {
    capacity: usize,
    tick: u64,
    entries: HashMap<K, (V, u64)>,
}

impl<K, V> BoundedLru<K, V>
where
    K: Eq + Hash,
{
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|(v, _)| v)
    }

    fn get_mut_touch(&mut self, key: &K) -> Option<&V> {
        let t = self.next_tick();
        if let Some((v, last_used)) = self.entries.get_mut(key) {
            *last_used = t;
            Some(v)
        } else {
            None
        }
    }

    fn contains_key(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    fn insert(&mut self, key: K, value: V) {
        let t = self.next_tick();
        if self.entries.contains_key(&key) {
            self.entries.insert(key, (value, t));
            return;
        }
        if self.entries.len() >= self.capacity {
            self.evict_lru();
        }
        self.entries.insert(key, (value, t));
    }

    fn evict_lru(&mut self) {
        let min_tick = self
            .entries
            .values()
            .map(|(_, last_used)| *last_used)
            .min();
        if let Some(target_tick) = min_tick {
            let mut removed = false;
            self.entries.retain(|_, (_, last_used)| {
                if !removed && *last_used == target_tick {
                    removed = true;
                    false
                } else {
                    true
                }
            });
        }
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        self.entries.remove(key).map(|(v, _)| v)
    }

    fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(&K, &V) -> bool,
    {
        self.entries.retain(|k, (v, _)| predicate(k, v));
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.tick = 0;
    }
}

/// Normalizes a database/schema or table identifier for case-insensitive cache lookup.
#[inline]
pub fn normalize_catalog_key(name: &str) -> String {
    name.trim()
        .trim_matches(|c| c == '`' || c == '"')
        .to_ascii_lowercase()
}

/// Zero-heap-allocation normalized key (for identifiers up to 24 bytes) via `CompactString`.
#[inline]
fn normalize_catalog_key_compact(name: &str) -> CompactString {
    let trimmed = name.trim().trim_matches(|c| c == '`' || c == '"');
    let mut out = CompactString::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        out.push(ch.to_ascii_lowercase());
    }
    out
}

/// Zero-allocation ASCII case-insensitive comparison after trimming whitespace and SQL quotes.
#[inline]
pub fn eq_normalized_ident(a: &str, b: &str) -> bool {
    let a = a.trim().trim_matches(|c| c == '`' || c == '"');
    let b = b.trim().trim_matches(|c| c == '`' || c == '"');
    a.eq_ignore_ascii_case(b)
}

/// Kind of cached relation inside a database/schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachedObjectKind {
    Table,
    View,
}

/// Per-connection metadata catalog with bounded LRU caches.
#[derive(Debug, Clone)]
pub struct ConnectionCatalog {
    limits: CatalogLruLimits,
    databases: Option<Vec<DatabaseInfo>>,
    tables_by_db: BoundedLru<CompactString, Vec<TableInfo>>,
    views_by_db: BoundedLru<CompactString, Vec<ViewInfo>>,
    columns_by_table: BoundedLru<(CompactString, CompactString), Vec<ColumnDefinition>>,
    foreign_keys_by_table: BoundedLru<(CompactString, CompactString), Vec<ForeignKeyInfo>>,
    routines_by_db: BoundedLru<CompactString, Vec<RoutineInfo>>,
}

impl Default for ConnectionCatalog {
    fn default() -> Self {
        Self::new(CatalogLruLimits::default())
    }
}

impl ConnectionCatalog {
    pub fn new(limits: CatalogLruLimits) -> Self {
        Self {
            limits,
            databases: None,
            tables_by_db: BoundedLru::new(limits.max_databases_cached),
            views_by_db: BoundedLru::new(limits.max_databases_cached),
            columns_by_table: BoundedLru::new(limits.max_tables_cached),
            foreign_keys_by_table: BoundedLru::new(limits.max_tables_cached),
            routines_by_db: BoundedLru::new(limits.max_databases_cached),
        }
    }

    pub fn limits(&self) -> CatalogLruLimits {
        self.limits
    }

    pub fn databases(&self) -> Option<&[DatabaseInfo]> {
        self.databases.as_deref()
    }

    pub fn set_databases(&mut self, databases: Vec<DatabaseInfo>) {
        self.databases = Some(databases);
    }

    /// Resolves a database/schema name (case-insensitively) against cached databases.
    pub fn resolve_database_name(&self, name: &str) -> Option<&str> {
        self.databases.as_deref()?.iter().find_map(|db| {
            if eq_normalized_ident(&db.name, name) {
                Some(db.name.as_str())
            } else {
                None
            }
        })
    }

    pub fn has_tables(&self, database: &str) -> bool {
        self.tables_by_db
            .contains_key(&normalize_catalog_key_compact(database))
    }

    pub fn tables(&self, database: &str) -> Option<&[TableInfo]> {
        self.tables_by_db
            .get(&normalize_catalog_key_compact(database))
            .map(Vec::as_slice)
    }

    pub fn touch_tables(&mut self, database: &str) -> Option<&[TableInfo]> {
        self.tables_by_db
            .get_mut_touch(&normalize_catalog_key_compact(database))
            .map(Vec::as_slice)
    }

    pub fn set_tables(&mut self, database: &str, tables: Vec<TableInfo>) {
        self.tables_by_db
            .insert(normalize_catalog_key_compact(database), tables);
    }

    pub fn has_views(&self, database: &str) -> bool {
        self.views_by_db
            .contains_key(&normalize_catalog_key_compact(database))
    }

    pub fn views(&self, database: &str) -> Option<&[ViewInfo]> {
        self.views_by_db
            .get(&normalize_catalog_key_compact(database))
            .map(Vec::as_slice)
    }

    pub fn set_views(&mut self, database: &str, views: Vec<ViewInfo>) {
        self.views_by_db
            .insert(normalize_catalog_key_compact(database), views);
    }

    pub fn has_columns(&self, database: &str, table: &str) -> bool {
        let key = (
            normalize_catalog_key_compact(database),
            normalize_catalog_key_compact(table),
        );
        self.columns_by_table.contains_key(&key)
    }

    pub fn columns(&self, database: &str, table: &str) -> Option<&[ColumnDefinition]> {
        let key = (
            normalize_catalog_key_compact(database),
            normalize_catalog_key_compact(table),
        );
        self.columns_by_table.get(&key).map(Vec::as_slice)
    }

    pub fn touch_columns(&mut self, database: &str, table: &str) -> Option<&[ColumnDefinition]> {
        let key = (
            normalize_catalog_key_compact(database),
            normalize_catalog_key_compact(table),
        );
        self.columns_by_table.get_mut_touch(&key).map(Vec::as_slice)
    }

    pub fn set_columns(&mut self, database: &str, table: &str, columns: Vec<ColumnDefinition>) {
        let key = (
            normalize_catalog_key_compact(database),
            normalize_catalog_key_compact(table),
        );
        self.columns_by_table.insert(key, columns);
    }

    pub fn has_foreign_keys(&self, database: &str, table: &str) -> bool {
        let key = (
            normalize_catalog_key_compact(database),
            normalize_catalog_key_compact(table),
        );
        self.foreign_keys_by_table.contains_key(&key)
    }

    pub fn foreign_keys(&self, database: &str, table: &str) -> Option<&[ForeignKeyInfo]> {
        let key = (
            normalize_catalog_key_compact(database),
            normalize_catalog_key_compact(table),
        );
        self.foreign_keys_by_table.get(&key).map(Vec::as_slice)
    }

    pub fn set_foreign_keys(
        &mut self,
        database: &str,
        table: &str,
        foreign_keys: Vec<ForeignKeyInfo>,
    ) {
        let key = (
            normalize_catalog_key_compact(database),
            normalize_catalog_key_compact(table),
        );
        self.foreign_keys_by_table.insert(key, foreign_keys);
    }

    pub fn has_routines(&self, database: &str) -> bool {
        self.routines_by_db
            .contains_key(&normalize_catalog_key_compact(database))
    }

    pub fn routines(&self, database: &str) -> Option<&[RoutineInfo]> {
        self.routines_by_db
            .get(&normalize_catalog_key_compact(database))
            .map(Vec::as_slice)
    }

    pub fn set_routines(&mut self, database: &str, mut routines: Vec<RoutineInfo>) {
        if routines.len() > self.limits.max_routines_per_database {
            routines.truncate(self.limits.max_routines_per_database);
        }
        self.routines_by_db
            .insert(normalize_catalog_key_compact(database), routines);
    }

    /// Checks whether a table or view exists in the cached objects for `database`.
    pub fn find_object_kind(&self, database: &str, name: &str) -> Option<CachedObjectKind> {
        if let Some(tables) = self.tables(database)
            && tables.iter().any(|t| eq_normalized_ident(&t.name, name))
        {
            return Some(CachedObjectKind::Table);
        }
        if let Some(views) = self.views(database)
            && views.iter().any(|v| eq_normalized_ident(&v.name, name))
        {
            return Some(CachedObjectKind::View);
        }
        None
    }

    /// Returns the number of cached database table lists.
    pub fn cached_database_count(&self) -> usize {
        self.tables_by_db.len()
    }

    /// Returns the number of cached table column lists.
    pub fn cached_table_count(&self) -> usize {
        self.columns_by_table.len()
    }

    /// Invalidates all cached metadata for a single database/schema.
    pub fn invalidate_database(&mut self, database: &str) {
        let db_key = normalize_catalog_key_compact(database);
        self.tables_by_db.remove(&db_key);
        self.views_by_db.remove(&db_key);
        self.routines_by_db.remove(&db_key);
        self.columns_by_table.retain(|(db, _), _| db != &db_key);
        self.foreign_keys_by_table
            .retain(|(db, _), _| db != &db_key);
    }

    /// Invalidates cached columns and foreign keys for a single table.
    pub fn invalidate_table(&mut self, database: &str, table: &str) {
        let key = (
            normalize_catalog_key_compact(database),
            normalize_catalog_key_compact(table),
        );
        self.columns_by_table.remove(&key);
        self.foreign_keys_by_table.remove(&key);
    }

    /// Estimates approximate memory usage (bytes) of this connection's metadata cache.
    pub fn estimated_memory_bytes(&self) -> usize {
        let mut total = size_of::<Self>();
        if let Some(dbs) = &self.databases {
            total += dbs.capacity() * size_of::<DatabaseInfo>()
                + dbs.iter().map(|d| d.name.capacity()).sum::<usize>();
        }
        for (k, (tables, _)) in &self.tables_by_db.entries {
            total += compact_heap(k)
                + tables.capacity() * size_of::<TableInfo>()
                + tables
                    .iter()
                    .map(|t| {
                        t.name.capacity()
                            + t.engine.as_ref().map_or(0, String::capacity)
                            + t.comment.as_ref().map_or(0, String::capacity)
                    })
                    .sum::<usize>();
        }
        for (k, (views, _)) in &self.views_by_db.entries {
            total += compact_heap(k)
                + views.capacity() * size_of::<ViewInfo>()
                + views
                    .iter()
                    .map(|v| v.name.capacity() + v.definition.as_ref().map_or(0, String::capacity))
                    .sum::<usize>();
        }
        for ((db, tbl), (cols, _)) in &self.columns_by_table.entries {
            total += compact_heap(db)
                + compact_heap(tbl)
                + cols.capacity() * size_of::<ColumnDefinition>()
                + cols
                    .iter()
                    .map(|c| {
                        c.name.capacity()
                            + c.data_type.capacity()
                            + c.default_value.as_ref().map_or(0, String::capacity)
                            + c.extra.as_ref().map_or(0, String::capacity)
                            + c.comment.as_ref().map_or(0, String::capacity)
                    })
                    .sum::<usize>();
        }
        for ((db, tbl), (fks, _)) in &self.foreign_keys_by_table.entries {
            total += compact_heap(db)
                + compact_heap(tbl)
                + fks.capacity() * size_of::<ForeignKeyInfo>()
                + fks
                    .iter()
                    .map(|fk| {
                        fk.name.capacity()
                            + fk.table_name.capacity()
                            + fk.columns.iter().map(String::capacity).sum::<usize>()
                            + fk.referenced_table.capacity()
                            + fk.referenced_columns
                                .iter()
                                .map(String::capacity)
                                .sum::<usize>()
                            + fk.referenced_schema.as_ref().map_or(0, String::capacity)
                            + fk.on_update.as_ref().map_or(0, String::capacity)
                            + fk.on_delete.as_ref().map_or(0, String::capacity)
                    })
                    .sum::<usize>();
        }
        for (k, (routines, _)) in &self.routines_by_db.entries {
            total += compact_heap(k)
                + routines.capacity() * size_of::<RoutineInfo>()
                + routines
                    .iter()
                    .map(|r| {
                        r.name.capacity() + r.return_type.as_ref().map_or(0, String::capacity)
                    })
                    .sum::<usize>();
        }
        total
    }

    /// Clears all cached metadata for this connection.
    pub fn clear(&mut self) {
        self.databases = None;
        self.tables_by_db.clear();
        self.views_by_db.clear();
        self.columns_by_table.clear();
        self.foreign_keys_by_table.clear();
        self.routines_by_db.clear();
    }
}

/// Multi-connection registry of lazy, memory-bounded [`ConnectionCatalog`] caches.
#[derive(Debug, Clone)]
pub struct MetadataCatalogCache {
    limits: CatalogLruLimits,
    catalogs: HashMap<Uuid, ConnectionCatalog>,
}

impl Default for MetadataCatalogCache {
    fn default() -> Self {
        Self::new(CatalogLruLimits::default())
    }
}

impl MetadataCatalogCache {
    pub fn new(limits: CatalogLruLimits) -> Self {
        Self {
            limits,
            catalogs: HashMap::new(),
        }
    }

    pub fn get(&self, connection_id: Uuid) -> Option<&ConnectionCatalog> {
        self.catalogs.get(&connection_id)
    }

    pub fn get_or_create(&mut self, connection_id: Uuid) -> &mut ConnectionCatalog {
        let limits = self.limits;
        self.catalogs
            .entry(connection_id)
            .or_insert_with(|| ConnectionCatalog::new(limits))
    }

    pub fn invalidate_connection(&mut self, connection_id: Uuid) {
        self.catalogs.remove(&connection_id);
    }

    pub fn invalidate_database(&mut self, connection_id: Uuid, database: &str) {
        if let Some(cat) = self.catalogs.get_mut(&connection_id) {
            cat.invalidate_database(database);
        }
    }

    pub fn invalidate_table(&mut self, connection_id: Uuid, database: &str, table: &str) {
        if let Some(cat) = self.catalogs.get_mut(&connection_id) {
            cat.invalidate_table(database, table);
        }
    }

    pub fn clear_all(&mut self) {
        self.catalogs.clear();
    }

    /// Estimates approximate total memory usage (bytes) across all cached connections.
    pub fn estimated_memory_bytes(&self) -> usize {
        size_of::<Self>()
            + self
                .catalogs
                .values()
                .map(ConnectionCatalog::estimated_memory_bytes)
                .sum::<usize>()
    }
}

#[inline]
fn compact_heap(s: &CompactString) -> usize {
    if s.is_heap_allocated() {
        s.capacity()
    } else {
        0
    }
}
