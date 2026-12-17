//! The object tree, flattened into the rows the navigator draws.
//!
//! The hierarchy is produced as a flat list rather than as nested nodes: the view renders one
//! `for` loop, and selection, scrolling, and keyboard traversal stay ordinary list operations.
//! Depth is carried on each row, which is all the view needs to indent it.
//!
//! Levels: server → database → schema → Tables / Views / Sequences / Functions → object. Everything below a
//! server comes from introspecting a live session and is loaded lazily, the first time its
//! parent is opened; until it arrives the parent shows a "Loading…" row, and a failure shows
//! the server's message in place of children — never invented placeholders.

use std::collections::{HashMap, HashSet};

use crate::backend::{Catalog, ObjectInfo, ObjectKind};
use crate::model::ServerProfile;

/// Prefix of a row in the Pinned folder; the rest is the pinned node's own id.
pub const PIN_PREFIX: &str = "pin\u{1f}";

/// Separates the parts of a node id. Not a character that appears in SQL names in practice,
/// and never one a user types into a search box.
const SEP: char = '\u{1f}';

/// One visible line of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub label: String,
    /// Picks the icon and its colour in the view.
    pub kind: &'static str,
    /// Indent level; servers are 0.
    pub depth: i32,
    pub expandable: bool,
    pub expanded: bool,
    /// Connection status tag, for server rows only.
    pub status: &'static str,
    pub badge: String,
    pub dimmed: bool,
}

/// What a tree id points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Server(u32),
    Database {
        server: u32,
        database: String,
    },
    Schema {
        server: u32,
        database: String,
        schema: String,
    },
    Group {
        server: u32,
        database: String,
        schema: String,
        kind: ObjectKind,
    },
    Object {
        server: u32,
        database: String,
        schema: String,
        name: String,
        kind: ObjectKind,
    },
    /// A folder of a server (`databases`, `administer`, `sysinfo`; `database` empty) or of a
    /// database (`schemas`, `roles`).
    Folder {
        server: u32,
        database: String,
        part: String,
    },
    /// A role, in a database's Roles folder.
    Role {
        server: u32,
        database: String,
        role: String,
    },
    /// A folder below an object: `columns`, `indexes` … (see [`PARTS`]).
    Part {
        server: u32,
        database: String,
        schema: String,
        name: String,
        kind: ObjectKind,
        part: String,
    },
    /// One entry in such a folder: a column, an index, a trigger …
    Item {
        server: u32,
        database: String,
        schema: String,
        name: String,
        kind: ObjectKind,
        part: String,
        item: String,
    },
}

/// The folders below an object, in their display order, with their headings.
pub const PARTS: [(&str, &str); 9] = [
    ("columns", "Columns"),
    ("constraints", "Constraints"),
    ("fks", "Foreign Keys"),
    ("indexes", "Indexes"),
    ("references", "References"),
    ("dependencies", "Dependencies"),
    ("partitions", "Partitions"),
    ("triggers", "Triggers"),
    ("policies", "Policies"),
];

/// The folders an object of `kind` has.
#[must_use]
pub fn parts_of(kind: ObjectKind) -> &'static [&'static str] {
    match kind {
        ObjectKind::Table => &[
            "columns",
            "constraints",
            "fks",
            "indexes",
            "references",
            "dependencies",
            "partitions",
            "triggers",
            "policies",
        ],
        ObjectKind::View => &["columns", "dependencies"],
        ObjectKind::MaterializedView => &["columns", "indexes", "dependencies"],
        ObjectKind::Function => &["dependencies"],
        _ => &[],
    }
}

impl Node {
    /// The stable id of this node.
    #[must_use]
    pub fn id(&self) -> String {
        let parts: Vec<String> = match self {
            Self::Server(s) => vec!["srv".into(), s.to_string()],
            Self::Database { server, database } => {
                vec!["db".into(), server.to_string(), database.clone()]
            },
            Self::Schema {
                server,
                database,
                schema,
            } => {
                vec![
                    "sc".into(),
                    server.to_string(),
                    database.clone(),
                    schema.clone(),
                ]
            },
            Self::Group {
                server,
                database,
                schema,
                kind,
            } => vec![
                "grp".into(),
                server.to_string(),
                database.clone(),
                schema.clone(),
                kind_tag(*kind).into(),
            ],
            Self::Object {
                server,
                database,
                schema,
                name,
                kind,
            } => vec![
                "obj".into(),
                server.to_string(),
                database.clone(),
                schema.clone(),
                kind_tag(*kind).into(),
                name.clone(),
            ],
            Self::Folder {
                server,
                database,
                part,
            } => vec![
                "fld".into(),
                server.to_string(),
                database.clone(),
                part.clone(),
            ],
            Self::Role {
                server,
                database,
                role,
            } => vec![
                "rol".into(),
                server.to_string(),
                database.clone(),
                role.clone(),
            ],
            Self::Part {
                server,
                database,
                schema,
                name,
                kind,
                part,
            } => vec![
                "prt".into(),
                server.to_string(),
                database.clone(),
                schema.clone(),
                kind_tag(*kind).into(),
                name.clone(),
                part.clone(),
            ],
            Self::Item {
                server,
                database,
                schema,
                name,
                kind,
                part,
                item,
            } => vec![
                "itm".into(),
                server.to_string(),
                database.clone(),
                schema.clone(),
                kind_tag(*kind).into(),
                name.clone(),
                part.clone(),
                item.clone(),
            ],
        };
        parts.join(&SEP.to_string())
    }

    /// Parse an id produced by [`Node::id`].
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        let parts: Vec<&str> = id.split(SEP).collect();
        let server = parts.get(1)?.parse().ok()?;
        let s = |i: usize| parts.get(i).map(|p| (*p).to_owned());
        Some(match *parts.first()? {
            "srv" => Self::Server(server),
            "db" => Self::Database {
                server,
                database: s(2)?,
            },
            "sc" => Self::Schema {
                server,
                database: s(2)?,
                schema: s(3)?,
            },
            "grp" => Self::Group {
                server,
                database: s(2)?,
                schema: s(3)?,
                kind: kind_from_tag(parts.get(4)?)?,
            },
            "obj" => Self::Object {
                server,
                database: s(2)?,
                schema: s(3)?,
                kind: kind_from_tag(parts.get(4)?)?,
                name: s(5)?,
            },
            "fld" => Self::Folder {
                server,
                database: s(2)?,
                part: s(3)?,
            },
            "rol" => Self::Role {
                server,
                database: s(2)?,
                role: s(3)?,
            },
            "prt" => Self::Part {
                server,
                database: s(2)?,
                schema: s(3)?,
                kind: kind_from_tag(parts.get(4)?)?,
                name: s(5)?,
                part: s(6)?,
            },
            "itm" => Self::Item {
                server,
                database: s(2)?,
                schema: s(3)?,
                kind: kind_from_tag(parts.get(4)?)?,
                name: s(5)?,
                part: s(6)?,
                item: s(7)?,
            },
            _ => return None,
        })
    }

    /// The server this node lives on.
    #[must_use]
    pub const fn server(&self) -> u32 {
        match self {
            Self::Server(server)
            | Self::Database { server, .. }
            | Self::Schema { server, .. }
            | Self::Group { server, .. }
            | Self::Object { server, .. }
            | Self::Folder { server, .. }
            | Self::Role { server, .. }
            | Self::Part { server, .. }
            | Self::Item { server, .. } => *server,
        }
    }

    /// The database this node lives in, if it is below the server level.
    #[must_use]
    pub fn database(&self) -> Option<&str> {
        match self {
            Self::Server(_) => None,
            Self::Folder { database, .. } if database.is_empty() => None,
            Self::Folder { database, .. }
            | Self::Database { database, .. }
            | Self::Role { database, .. }
            | Self::Schema { database, .. }
            | Self::Group { database, .. }
            | Self::Object { database, .. }
            | Self::Part { database, .. }
            | Self::Item { database, .. } => Some(database),
        }
    }

    /// The object a folder or entry belongs to; any other node is its own owner.
    #[must_use]
    pub fn owner(&self) -> Self {
        match self {
            Self::Part {
                server,
                database,
                schema,
                name,
                kind,
                ..
            }
            | Self::Item {
                server,
                database,
                schema,
                name,
                kind,
                ..
            } => Self::Object {
                server: *server,
                database: database.clone(),
                schema: schema.clone(),
                name: name.clone(),
                kind: *kind,
            },
            Self::Folder {
                server, database, ..
            } if database.is_empty() => Self::Server(*server),
            Self::Folder {
                server, database, ..
            }
            | Self::Role {
                server, database, ..
            } => Self::Database {
                server: *server,
                database: database.clone(),
            },
            other => other.clone(),
        }
    }

    /// The object an entry stands for when it is one in its own right: a partition, a
    /// referencing table, a dependent view. Selecting it acts on that object.
    #[must_use]
    pub fn stands_for(&self) -> Option<Self> {
        let Self::Item {
            server,
            database,
            schema,
            part,
            item,
            ..
        } = self
        else {
            return None;
        };
        let (kind, name) = match part.as_str() {
            "partitions" => (ObjectKind::Table, item.clone()),
            "references" => (ObjectKind::Table, item.split('.').next()?.to_owned()),
            "dependencies" => {
                let mut parts = item.split(DEP_SEP);
                let kind = kind_from_tag(parts.next()?)?;
                let home = parts.next()?;
                let name = parts.next()?;
                return Some(Self::Object {
                    server: *server,
                    database: database.clone(),
                    schema: if home.is_empty() {
                        schema.clone()
                    } else {
                        home.to_owned()
                    },
                    name: name.to_owned(),
                    kind,
                });
            },
            _ => return None,
        };
        Some(Self::Object {
            server: *server,
            database: database.clone(),
            schema: schema.clone(),
            name,
            kind,
        })
    }
}

/// Between the kind, schema, name and manner in a dependency's key: a character no name holds,
/// and not `SEP`, which the key sits inside of in a node's id.
const DEP_SEP: &str = "\u{1e}";

/// The tag a kind is known by in ids and in the view (it also names the icon).
#[must_use]
pub const fn kind_tag(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Table => "table",
        ObjectKind::View => "view",
        ObjectKind::MaterializedView => "matview",
        ObjectKind::Sequence => "sequence",
        ObjectKind::Function => "function",
    }
}

fn kind_from_tag(tag: &str) -> Option<ObjectKind> {
    ObjectKind::ALL.into_iter().find(|k| kind_tag(*k) == tag)
}

/// State of something fetched from a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// Which nodes are open, and what has been loaded below them.
#[derive(Debug, Default)]
pub struct TreeState {
    expanded: HashSet<String>,
    databases: HashMap<u32, Load<Vec<String>>>,
    catalogs: HashMap<(u32, String), Load<Catalog>>,
    /// What an opened object holds (columns, indexes …), by the object's id.
    details: HashMap<String, Load<ObjectInfo>>,
    /// Row counts by object id, from Settings › Count rows.
    counts: HashMap<String, u64>,
    /// Settings: list `information_schema`; show column types beside column names.
    pub show_system: bool,
    pub column_types: bool,
    /// The Databases and Schemas folders start open; the ones the user closed.
    closed: HashSet<String>,
    /// Roles of a database, with a short note each (superuser, login).
    roles: HashMap<(u32, String), Load<Vec<RoleLine>>>,
    /// What System Info lists for a server: name and value.
    server_info: HashMap<u32, Vec<(String, String)>>,
    /// Nodes pinned to the top of the navigator, by id, in the order they were pinned.
    pub pins: Vec<String>,
    /// Every column of a database, for the search: (schema, table, column, type).
    column_index: HashMap<(u32, String), Vec<IndexedColumn>>,
}

/// Folders that start open, so a server still unfolds to its databases in one click.
fn open_by_default(id: &str) -> bool {
    id.starts_with("sfold")
        || matches!(Node::parse(id), Some(Node::Folder { part, .. }) if part == "databases" || part == "schemas")
}

/// A role in the navigator: its name and a short note (superuser, login, group).
pub type RoleLine = (String, String);

/// A column for the navigator search: schema, table, column, type.
pub type IndexedColumn = (String, String, String, String);

/// What the controller must fetch after a node was opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetch {
    Databases(u32),
    Catalog {
        server: u32,
        database: String,
    },
    /// An object was opened: describe it for its folders.
    Describe(Node),
    /// A Tables folder was opened and Settings asks for row counts.
    Counts(Node),
    /// A Roles folder was opened.
    Roles {
        server: u32,
        database: String,
    },
}

impl TreeState {
    /// An all-collapsed, empty tree.
    #[must_use]
    pub fn new() -> Self {
        Self {
            show_system: false,
            column_types: true,
            ..Self::default()
        }
    }

    /// Record what an object holds; the object's folders show it.
    pub fn set_details(&mut self, id: &str, load: Load<ObjectInfo>) {
        if let Load::Ready(info) = &load
            && let Some(n) = info.row_count
        {
            self.counts.insert(id.to_owned(), n);
        }
        self.details.insert(id.to_owned(), load);
    }

    /// What has been loaded for the object `id`, if it has.
    #[must_use]
    pub fn info(&self, id: &str) -> Option<&ObjectInfo> {
        match self.details.get(id) {
            Some(Load::Ready(info)) => Some(info),
            _ => None,
        }
    }

    /// Record the roles of a database.
    pub fn set_roles(&mut self, server: u32, database: &str, load: Load<Vec<RoleLine>>) {
        self.roles.insert((server, database.to_owned()), load);
    }

    /// Record what System Info shows for a server.
    pub fn set_server_info(&mut self, server: u32, facts: Vec<(String, String)>) {
        self.server_info.insert(server, facts);
    }

    /// Record every column of a database, so the search reaches tables not opened yet.
    pub fn set_column_index(&mut self, server: u32, database: &str, columns: Vec<IndexedColumn>) {
        self.column_index
            .insert((server, database.to_owned()), columns);
    }

    /// Databases whose catalog is loaded but whose columns are not indexed for the search.
    #[must_use]
    pub fn unindexed(&self) -> Vec<(u32, String)> {
        self.catalogs
            .iter()
            .filter(|(key, load)| {
                matches!(load, Load::Ready(_)) && !self.column_index.contains_key(*key)
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Record the row count of an object.
    pub fn set_count(&mut self, id: &str, rows: u64) {
        self.counts.insert(id.to_owned(), rows);
    }

    /// Open or close `id`. Returns the fetch an opening needs, if its children are not loaded.
    pub fn toggle(&mut self, id: &str) -> Option<Fetch> {
        if open_by_default(id) {
            if !self.closed.remove(id) {
                self.closed.insert(id.to_owned());
            }
            return None;
        }
        if self.expanded.remove(id) {
            return None;
        }
        self.expanded.insert(id.to_owned());
        self.fetch_for(id)
    }

    /// Open `id` (no-op if open). Returns the fetch it needs, like [`toggle`](Self::toggle).
    pub fn expand(&mut self, id: &str) -> Option<Fetch> {
        self.expanded.insert(id.to_owned());
        self.fetch_for(id)
    }

    /// Open every row above `node` so it shows, and return what has to be fetched for that
    /// (the database list, the catalog). The node itself is left as it is.
    pub fn reveal(&mut self, node: &Node) -> Vec<Fetch> {
        let server = node.server();
        let mut above = vec![
            Node::Server(server),
            Node::Folder {
                server,
                database: String::new(),
                part: "databases".into(),
            },
        ];
        if let Some(database) = node.database() {
            let database = database.to_owned();
            above.push(Node::Database {
                server,
                database: database.clone(),
            });
            if let Node::Object { schema, kind, .. } | Node::Group { schema, kind, .. } = node {
                above.push(Node::Folder {
                    server,
                    database: database.clone(),
                    part: "schemas".into(),
                });
                above.push(Node::Schema {
                    server,
                    database: database.clone(),
                    schema: schema.clone(),
                });
                if matches!(node, Node::Object { .. }) {
                    above.push(Node::Group {
                        server,
                        database,
                        schema: schema.clone(),
                        kind: *kind,
                    });
                }
            }
        }
        let mut fetches = Vec::new();
        for n in above {
            let id = n.id();
            self.closed.remove(&id);
            fetches.extend(self.expand(&id));
        }
        fetches
    }

    #[must_use]
    pub fn is_expanded(&self, id: &str) -> bool {
        self.is_open(id)
    }

    fn is_open(&self, id: &str) -> bool {
        if open_by_default(id) {
            !self.closed.contains(id)
        } else {
            self.expanded.contains(id)
        }
    }

    fn fetch_for(&mut self, id: &str) -> Option<Fetch> {
        match Node::parse(id)? {
            Node::Server(server) if !self.databases.contains_key(&server) => {
                self.databases.insert(server, Load::Loading);
                Some(Fetch::Databases(server))
            },
            Node::Database { server, database }
                if !self.catalogs.contains_key(&(server, database.clone())) =>
            {
                self.catalogs
                    .insert((server, database.clone()), Load::Loading);
                Some(Fetch::Catalog { server, database })
            },
            node @ Node::Object { .. } if !self.details.contains_key(id) => {
                self.details.insert(id.to_owned(), Load::Loading);
                Some(Fetch::Describe(node))
            },
            node @ Node::Group {
                kind: ObjectKind::Table,
                ..
            } => Some(Fetch::Counts(node)),
            Node::Folder {
                server,
                database,
                part,
            } if part == "roles" && !self.roles.contains_key(&(server, database.clone())) => {
                self.roles.insert((server, database.clone()), Load::Loading);
                Some(Fetch::Roles { server, database })
            },
            _ => None,
        }
    }

    /// Close every node.
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.closed.clear();
    }

    /// Record the database list of `server`.
    pub fn set_databases(&mut self, server: u32, result: Result<Vec<String>, String>) {
        self.databases.insert(server, into_load(result));
    }

    /// Record the catalog of one database.
    pub fn set_catalog(&mut self, server: u32, database: &str, result: Result<Catalog, String>) {
        self.catalogs
            .insert((server, database.to_owned()), into_load(result));
    }

    /// Start loading the catalog of a database that has none yet, loaded or loading; the
    /// navigator need not show it.
    pub fn want_catalog(&mut self, server: u32, database: &str) -> Option<Fetch> {
        let key = (server, database.to_owned());
        if self.catalogs.contains_key(&key) {
            return None;
        }
        self.catalogs.insert(key, Load::Loading);
        Some(Fetch::Catalog {
            server,
            database: database.to_owned(),
        })
    }

    /// The loaded catalog of a database, if any.
    #[must_use]
    pub fn catalog(&self, server: u32, database: &str) -> Option<&Catalog> {
        match self.catalogs.get(&(server, database.to_owned())) {
            Some(Load::Ready(catalog)) => Some(catalog),
            _ => None,
        }
    }

    /// Why loading the databases of `server` failed, if it did.
    #[must_use]
    pub fn databases_error(&self, server: u32) -> Option<&str> {
        match self.databases.get(&server) {
            Some(Load::Failed(message)) => Some(message),
            _ => None,
        }
    }

    /// The loaded databases of a server, if any.
    #[must_use]
    pub fn databases(&self, server: u32) -> Option<&[String]> {
        match self.databases.get(&server) {
            Some(Load::Ready(list)) => Some(list),
            _ => None,
        }
    }

    /// Forget everything loaded for `server` (it disconnected or its address changed), and
    /// close its subtree.
    pub fn forget_server(&mut self, server: u32) {
        self.databases.remove(&server);
        self.catalogs.retain(|(s, _), _| *s != server);
        self.roles.retain(|(s, _), _| *s != server);
        self.column_index.retain(|(s, _), _| *s != server);
        self.expanded
            .retain(|id| Node::parse(id).is_none_or(|n| n.server() != server));
    }

    /// Forget the catalog of one database, so the next opening reloads it.
    pub fn forget_catalog(&mut self, server: u32, database: &str) {
        self.catalogs.remove(&(server, database.to_owned()));
        let inside = |id: &String| {
            Node::parse(id).is_some_and(|n| n.server() == server && n.database() == Some(database))
        };
        self.details.retain(|id, _| !inside(id));
        self.counts.retain(|id, _| !inside(id));
        self.roles.remove(&(server, database.to_owned()));
        self.column_index.remove(&(server, database.to_owned()));
    }

    /// Drop what is loaded and return the fetches that re-load every open node.
    pub fn refresh(&mut self) -> Vec<Fetch> {
        self.databases.clear();
        self.catalogs.clear();
        self.details.clear();
        self.counts.clear();
        self.roles.clear();
        self.column_index.clear();
        let mut open: Vec<String> = self.expanded.iter().cloned().collect();
        open.sort();
        open.iter().filter_map(|id| self.fetch_for(id)).collect()
    }

    /// Flatten `servers` into the visible rows, in order. A non-empty `filter` keeps the rows
    /// whose label contains it (case-insensitive), plus the ancestors that lead to them, and
    /// opens those ancestors so the hits are visible.
    pub fn rows<'a>(
        &self,
        servers: impl Iterator<Item = &'a ServerProfile>,
        filter: &str,
    ) -> Vec<Row> {
        let needle = filter.trim().to_lowercase();
        let servers: Vec<&ServerProfile> = servers.collect();
        // Folders first (by name), then the servers without one.
        let mut folders: Vec<&str> = servers
            .iter()
            .map(|p| p.folder.as_str())
            .filter(|f| !f.is_empty())
            .collect();
        folders.sort_unstable();
        folders.dedup();
        let mut rows = Vec::new();
        // Pinned objects first, as one folder.
        if !self.pins.is_empty() {
            let mut inner = Vec::new();
            let mut hit = false;
            for id in &self.pins {
                let Some(node) = Node::parse(id) else {
                    continue;
                };
                let server_name = servers
                    .iter()
                    .find(|p| p.id == node.server())
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                let (label, kind, badge) = match &node {
                    Node::Server(_) => (server_name.clone(), "server", String::new()),
                    Node::Database { database, .. } => {
                        (database.clone(), "database", server_name.clone())
                    },
                    Node::Schema {
                        database, schema, ..
                    } => (schema.clone(), "schema", database.clone()),
                    Node::Object {
                        database,
                        schema,
                        name,
                        kind,
                        ..
                    } => (
                        if schema == "public" {
                            name.clone()
                        } else {
                            format!("{schema}.{name}")
                        },
                        kind_tag(*kind),
                        database.clone(),
                    ),
                    _ => continue,
                };
                let row = Row {
                    id: format!("{PIN_PREFIX}{id}"),
                    label,
                    kind,
                    depth: 1,
                    expandable: false,
                    expanded: false,
                    status: "",
                    badge,
                    dimmed: false,
                };
                hit |= emit(&mut inner, row, Vec::new(), &needle, false);
            }
            let id = format!("sfold{SEP}\u{1}pinned");
            let row = Row {
                expanded: self.is_open(&id),
                id,
                label: "Pinned".to_owned(),
                kind: "star",
                depth: 0,
                expandable: true,
                status: "",
                badge: self.pins.len().to_string(),
                dimmed: false,
            };
            emit(&mut rows, row, inner, &needle, hit);
        }
        for folder in folders {
            let id = format!("sfold{SEP}{folder}");
            let mut inner = Vec::new();
            let mut hit = false;
            for server in servers.iter().filter(|p| p.folder == folder) {
                hit |= self.server_rows(server, &needle, &mut inner);
            }
            for row in &mut inner {
                row.depth += 1;
            }
            let row = Row {
                expanded: self.is_open(&id),
                id,
                label: folder.to_owned(),
                kind: "folder",
                depth: 0,
                expandable: true,
                status: "",
                badge: servers
                    .iter()
                    .filter(|p| p.folder == folder)
                    .count()
                    .to_string(),
                dimmed: false,
            };
            emit(&mut rows, row, inner, &needle, hit);
        }
        for server in servers.iter().filter(|p| p.folder.is_empty()) {
            self.server_rows(server, &needle, &mut rows);
        }
        rows
    }

    /// A server and, when open, everything below it.
    fn server_rows(&self, server: &ServerProfile, needle: &str, out: &mut Vec<Row>) -> bool {
        let node = Node::Server(server.id);
        let mut row = self.row(&node, server.name.clone(), "server", 0, true);
        row.status = server.status.as_tag();
        let mut children = Vec::new();
        let child_hit = self.server_children(server.id, needle, &mut children);
        emit(out, row, children, needle, child_hit)
    }

    fn row(
        &self,
        node: &Node,
        label: String,
        kind: &'static str,
        depth: i32,
        expandable: bool,
    ) -> Row {
        let id = node.id();
        Row {
            expanded: expandable && self.is_open(&id),
            id,
            label,
            kind,
            depth,
            expandable,
            status: "",
            badge: String::new(),
            dimmed: false,
        }
    }

    /// Children of a server: the Databases folder, Server Monitor and System Info.
    fn server_children(&self, server: u32, needle: &str, out: &mut Vec<Row>) -> bool {
        let open = self.expanded.contains(&Node::Server(server).id());
        let Some(load) = self.databases.get(&server) else {
            return false;
        };
        match load {
            Load::Loading if open => {
                out.push(hint(server, "load", "Loading databases…", 1));
                false
            },
            Load::Failed(message) if open => {
                out.push(error_row(server, message, 1));
                false
            },
            Load::Ready(databases) => {
                let folder = |part: &str| Node::Folder {
                    server,
                    database: String::new(),
                    part: part.to_owned(),
                };
                let mut row = self.row(&folder("databases"), "Databases".into(), "folder", 1, true);
                row.badge = databases.len().to_string();
                let mut children = Vec::new();
                let hit = self.database_rows(server, databases, needle, &mut children);
                let mut any = emit(out, row, children, needle, hit);
                let admin = self.row(
                    &folder("administer"),
                    "Server Monitor".into(),
                    "monitor",
                    1,
                    false,
                );
                any |= emit(out, admin, Vec::new(), needle, false);
                let facts = self.server_info.get(&server).cloned().unwrap_or_default();
                let mut info = self.row(
                    &folder("sysinfo"),
                    "System Info".into(),
                    "info",
                    1,
                    !facts.is_empty(),
                );
                info.badge = String::new();
                let mut lines = Vec::new();
                let mut fact_hit = false;
                for (name, value) in facts {
                    let line = Row {
                        id: format!("fact{SEP}{server}{SEP}{name}"),
                        label: name,
                        kind: "fact",
                        depth: 2,
                        expandable: false,
                        expanded: false,
                        status: "",
                        badge: value,
                        dimmed: false,
                    };
                    fact_hit |= emit(&mut lines, line, Vec::new(), needle, false);
                }
                any |= emit(out, info, lines, needle, fact_hit);
                any
            },
            _ => false,
        }
    }

    /// The databases of a server, inside its Databases folder.
    fn database_rows(
        &self,
        server: u32,
        databases: &[String],
        needle: &str,
        out: &mut Vec<Row>,
    ) -> bool {
        let mut hit = false;
        for database in databases {
            let node = Node::Database {
                server,
                database: database.clone(),
            };
            let row = self.row(&node, database.clone(), "database", 2, true);
            let mut children = Vec::new();
            let child_hit = self.database_folders(server, database, needle, &mut children);
            hit |= emit(out, row, children, needle, child_hit);
        }
        if databases.is_empty() && needle.is_empty() {
            out.push(hint(server, "empty", "No databases", 2));
        }
        hit
    }

    /// Children of a database: the Schemas folder and Roles.
    fn database_folders(
        &self,
        server: u32,
        database: &str,
        needle: &str,
        out: &mut Vec<Row>,
    ) -> bool {
        let folder = |part: &str| Node::Folder {
            server,
            database: database.to_owned(),
            part: part.to_owned(),
        };
        let loaded = matches!(
            self.catalogs.get(&(server, database.to_owned())),
            Some(Load::Ready(_))
        );
        if !loaded {
            return self.database_children(server, database, needle, out);
        }
        let mut row = self.row(&folder("schemas"), "Schemas".into(), "folder", 3, true);
        if let Some(catalog) = self.catalog(server, database) {
            let shown = catalog
                .schemas
                .iter()
                .filter(|s| self.show_system || s.as_str() != "information_schema")
                .count();
            row.badge = shown.to_string();
        }
        let mut children = Vec::new();
        let hit = self.database_children(server, database, needle, &mut children);
        let mut any = emit(out, row, children, needle, hit);
        let mut roles = self.row(&folder("roles"), "Roles".into(), "shield", 3, true);
        let mut children = Vec::new();
        let mut role_hit = false;
        match self.roles.get(&(server, database.to_owned())) {
            Some(Load::Ready(list)) => {
                roles.badge = list.len().to_string();
                for (name, note) in list {
                    let node = Node::Role {
                        server,
                        database: database.to_owned(),
                        role: name.clone(),
                    };
                    let mut row = self.row(&node, name.clone(), "role", 4, false);
                    row.badge.clone_from(note);
                    role_hit |= emit(&mut children, row, Vec::new(), needle, false);
                }
                if list.is_empty() && needle.is_empty() {
                    children.push(hint(
                        server,
                        &format!("noroles{SEP}{database}"),
                        "No roles created yet",
                        4,
                    ));
                }
            },
            Some(Load::Loading) => children.push(hint(
                server,
                &format!("roles{SEP}{database}"),
                "Loading…",
                4,
            )),
            Some(Load::Failed(message)) => children.push(error_row(server, message, 4)),
            None => {},
        }
        any |= emit(out, roles, children, needle, role_hit);
        any
    }

    fn database_children(
        &self,
        server: u32,
        database: &str,
        needle: &str,
        out: &mut Vec<Row>,
    ) -> bool {
        let open = self.expanded.contains(
            &Node::Database {
                server,
                database: database.to_owned(),
            }
            .id(),
        );
        let Some(load) = self.catalogs.get(&(server, database.to_owned())) else {
            return false;
        };
        let catalog = match load {
            Load::Ready(catalog) => catalog,
            Load::Loading => {
                if open {
                    out.push(hint(
                        server,
                        &format!("load{SEP}{database}"),
                        "Loading objects…",
                        3,
                    ));
                }
                return false;
            },
            Load::Failed(message) => {
                if open {
                    out.push(error_row(server, message, 3));
                }
                return false;
            },
        };

        let mut hit = false;
        for schema in &catalog.schemas {
            if !self.show_system && schema == "information_schema" {
                continue;
            }
            let node = Node::Schema {
                server,
                database: database.to_owned(),
                schema: schema.clone(),
            };
            let mut row = self.row(&node, schema.clone(), "schema", 4, true);
            // The standard's catalog is read-only and rarely what anyone is looking for.
            row.dimmed = schema == "information_schema";
            let mut children = Vec::new();
            let mut child_hit = false;
            for kind in ObjectKind::ALL {
                let objects: Vec<&str> = catalog
                    .objects
                    .iter()
                    .filter(|o| o.schema == *schema && o.kind == kind)
                    .map(|o| o.name.as_str())
                    .collect();
                if objects.is_empty() {
                    continue;
                }
                let group = Node::Group {
                    server,
                    database: database.to_owned(),
                    schema: schema.clone(),
                    kind,
                };
                let mut group_row = self.row(&group, kind.plural().to_owned(), "folder", 5, true);
                group_row.badge = objects.len().to_string();
                let mut leaves = Vec::new();
                let mut leaf_hit = false;
                for name in objects {
                    let leaf = Node::Object {
                        server,
                        database: database.to_owned(),
                        schema: schema.clone(),
                        name: name.to_owned(),
                        kind,
                    };
                    let expandable = !parts_of(kind).is_empty();
                    let mut leaf_row =
                        self.row(&leaf, name.to_owned(), kind_tag(kind), 6, expandable);
                    if let Some(n) = self.counts.get(&leaf_row.id) {
                        leaf_row.badge = compact(*n);
                    }
                    let mut inner = Vec::new();
                    let inner_hit = self.object_children(&leaf, needle, &mut inner);
                    leaf_hit |= emit(&mut leaves, leaf_row, inner, needle, inner_hit);
                }
                child_hit |= emit(&mut children, group_row, leaves, needle, leaf_hit);
            }
            let has_objects = catalog.objects.iter().any(|o| o.schema == *schema);
            if !has_objects && self.expanded.contains(&node.id()) && needle.is_empty() {
                children.push(hint(
                    server,
                    &format!("none{SEP}{database}{SEP}{schema}"),
                    "Empty schema",
                    5,
                ));
            }
            hit |= emit(out, row, children, needle, child_hit);
        }
        hit
    }
}

impl TreeState {
    /// The folders below an opened object, and their entries.
    fn object_children(&self, object: &Node, needle: &str, out: &mut Vec<Row>) -> bool {
        let Node::Object {
            server,
            database,
            schema,
            name,
            kind,
        } = object
        else {
            return false;
        };
        let id = object.id();
        let open = self.expanded.contains(&id);
        // While searching, a table not opened yet still shows the columns that match.
        let indexed;
        let info = match self.details.get(&id) {
            Some(Load::Ready(info)) => info,
            _ if !needle.is_empty() => {
                let Some(all) = self.column_index.get(&(*server, database.clone())) else {
                    return false;
                };
                indexed = ObjectInfo {
                    columns: all
                        .iter()
                        .filter(|(sc, t, _, _)| sc == schema && t == name)
                        .map(|(_, _, c, ty)| crate::backend::ColumnDef {
                            name: c.clone(),
                            data_type: ty.clone(),
                            type_spec: ty.clone(),
                            nullable: true,
                            default: None,
                            comment: None,
                        })
                        .collect(),
                    ..ObjectInfo::default()
                };
                &indexed
            },
            Some(Load::Loading) if open => {
                out.push(hint(*server, &format!("load{SEP}{id}"), "Loading…", 7));
                return false;
            },
            Some(Load::Failed(message)) if open => {
                out.push(error_row(*server, message, 7));
                return false;
            },
            _ => return false,
        };
        let mut hit = false;
        for part in parts_of(*kind) {
            let heading = PARTS
                .iter()
                .find(|(tag, _)| tag == part)
                .map_or(*part, |(_, h)| *h);
            let folder = Node::Part {
                server: *server,
                database: database.clone(),
                schema: schema.clone(),
                name: name.clone(),
                kind: *kind,
                part: (*part).to_owned(),
            };
            let entries = entries(info, part, self.column_types);
            let mut row = self.row(
                &folder,
                heading.to_owned(),
                "folder",
                7,
                !entries.is_empty(),
            );
            row.badge = if entries.is_empty() {
                String::new()
            } else {
                entries.len().to_string()
            };
            row.dimmed = entries.is_empty();
            let mut leaves = Vec::new();
            let mut leaf_hit = false;
            for entry in entries {
                let node = Node::Item {
                    server: *server,
                    database: database.clone(),
                    schema: schema.clone(),
                    name: name.clone(),
                    kind: *kind,
                    part: (*part).to_owned(),
                    item: entry.key,
                };
                let mut leaf = self.row(&node, entry.label, entry.icon, 8, false);
                leaf.badge = entry.badge;
                leaf_hit |= emit(&mut leaves, leaf, Vec::new(), needle, false);
            }
            hit |= emit(out, row, leaves, needle, leaf_hit);
        }
        hit
    }
}

/// One entry in an object's folder.
struct Entry {
    /// What the entry's id carries: a column or index name, `kind:name` for a dependency.
    key: String,
    label: String,
    icon: &'static str,
    badge: String,
}

/// The icon of a column, from its SQL type: 123, A‑Z, a clock …
#[must_use]
pub fn column_icon(data_type: &str) -> &'static str {
    let t = data_type.to_lowercase();
    if t.starts_with("vector") {
        "col-vector"
    } else if t.contains("int")
        || t.contains("numeric")
        || t.contains("decimal")
        || t.contains("real")
        || t.contains("double")
        || t.contains("float")
        || t.contains("serial")
        || t.contains("money")
    {
        "col-number"
    } else if t.contains("time") || t.contains("date") || t.contains("interval") {
        "col-time"
    } else if t.starts_with("bool") {
        "col-bool"
    } else if t.contains("json") {
        "col-json"
    } else if t.contains("uuid") {
        "col-uuid"
    } else if t.contains("bytea") || t.contains("binary") {
        "col-binary"
    } else if t.ends_with("[]") || t.contains("array") {
        "col-array"
    } else {
        "col-text"
    }
}

/// The entries of folder `part` of a described object.
fn entries(info: &ObjectInfo, part: &str, column_types: bool) -> Vec<Entry> {
    let key_cols: Vec<&str> = info
        .constraints
        .iter()
        .filter(|c| c.kind == "PRIMARY KEY")
        .flat_map(|c| c.columns.iter().map(String::as_str))
        .collect();
    let fk_cols: Vec<&str> = info
        .constraints
        .iter()
        .filter(|c| c.kind == "FOREIGN KEY")
        .flat_map(|c| c.columns.iter().map(String::as_str))
        .collect();
    let list = |cols: &[String]| cols.join(", ");
    match part {
        "columns" => info
            .columns
            .iter()
            .map(|c| Entry {
                key: c.name.clone(),
                label: if column_types {
                    format!("{} ({})", c.name, c.type_spec)
                } else {
                    c.name.clone()
                },
                icon: column_icon(&c.type_spec),
                badge: if key_cols.contains(&c.name.as_str()) {
                    "PK".to_owned()
                } else if fk_cols.contains(&c.name.as_str()) {
                    "FK".to_owned()
                } else if !c.nullable {
                    "NOT NULL".to_owned()
                } else {
                    String::new()
                },
            })
            .collect(),
        "constraints" => info
            .constraints
            .iter()
            .filter(|c| c.kind != "FOREIGN KEY")
            .map(|c| Entry {
                key: c.name.clone(),
                label: if c.columns.is_empty() {
                    c.name.clone()
                } else {
                    format!("{} ({})", c.name, list(&c.columns))
                },
                icon: if c.kind == "CHECK" { "check" } else { "key" },
                badge: match c.kind.as_str() {
                    "PRIMARY KEY" => "PK".to_owned(),
                    other => other.to_owned(),
                },
            })
            .collect(),
        "fks" => info
            .constraints
            .iter()
            .filter(|c| c.kind == "FOREIGN KEY")
            .map(|c| Entry {
                key: c.name.clone(),
                label: match &c.references {
                    Some((table, cols)) => {
                        format!(
                            "{} ({}) to {table} ({})",
                            c.name,
                            list(&c.columns),
                            list(cols)
                        )
                    },
                    None => c.name.clone(),
                },
                icon: "link",
                badge: String::new(),
            })
            .collect(),
        "indexes" => info
            .indexes
            .iter()
            .map(|i| Entry {
                key: i.name.clone(),
                label: format!("{} ({})", i.name, list(&i.columns)),
                icon: "index",
                badge: if i.unique {
                    "UNIQUE".to_owned()
                } else {
                    String::new()
                },
            })
            .collect(),
        "references" => info
            .referenced_by
            .iter()
            .map(|r| Entry {
                key: format!("{}.{}", r.table, r.constraint),
                label: format!("{} ({}) by {}", r.table, list(&r.columns), r.constraint),
                icon: "link",
                badge: String::new(),
            })
            .collect(),
        "dependencies" => info
            .uses
            .iter()
            .map(|d| (d, "uses"))
            .chain(info.used_by.iter().map(|d| (d, "used by")))
            .map(|(d, way)| Entry {
                key: [kind_tag(d.kind), &d.schema, &d.name, &d.via].join(DEP_SEP),
                label: if d.via.is_empty() {
                    d.name.clone()
                } else {
                    format!("{} ({})", d.name, d.via)
                },
                icon: kind_tag(d.kind),
                badge: way.to_owned(),
            })
            .collect(),
        "partitions" => info
            .partitions
            .iter()
            .map(|(p, _)| Entry {
                key: p.clone(),
                label: p.clone(),
                icon: "table",
                badge: String::new(),
            })
            .collect(),
        "triggers" => info
            .triggers
            .iter()
            .map(|t| Entry {
                key: t.name.clone(),
                label: t.name.clone(),
                icon: "bolt",
                badge: if t.enabled {
                    format!("{} {}", t.timing, t.events)
                } else {
                    "disabled".to_owned()
                },
            })
            .collect(),
        "policies" => info
            .policies
            .iter()
            .map(|p| Entry {
                key: p.name.clone(),
                label: p.name.clone(),
                icon: "shield",
                badge: p.command.clone(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A row count the way a tree badge has room for: 950, 12K, 3.4M.
#[must_use]
pub fn compact(n: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let f = n as f64;
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{}K", (f / 1_000.0).round()),
        1_000_000..=9_999_999 => format!("{:.1}M", f / 1_000_000.0),
        10_000_000..=999_999_999 => format!("{}M", (f / 1_000_000.0).round()),
        _ => format!("{:.1}B", f / 1_000_000_000.0),
    }
}

/// Push `row` (and, when open or when the filter found something below it, its `children`)
/// into `out`. Returns whether this row or anything below it matched the filter.
fn emit(
    out: &mut Vec<Row>,
    mut row: Row,
    children: Vec<Row>,
    needle: &str,
    child_hit: bool,
) -> bool {
    if needle.is_empty() {
        let open = row.expanded;
        out.push(row);
        if open {
            out.extend(children);
        }
        return true;
    }
    let self_hit = row.label.to_lowercase().contains(needle);
    if !self_hit && !child_hit {
        return false;
    }
    if child_hit {
        // A hit inside a closed node would be invisible, so the path to it is opened.
        row.expanded = true;
    }
    let open = row.expanded;
    out.push(row);
    if open {
        out.extend(children);
    }
    true
}

fn into_load<T>(result: Result<T, String>) -> Load<T> {
    match result {
        Ok(value) => Load::Ready(value),
        Err(message) => Load::Failed(message),
    }
}

/// A non-interactive message row.
fn hint(server: u32, key: &str, label: &str, depth: i32) -> Row {
    Row {
        id: format!("hint{SEP}{server}{SEP}{key}"),
        label: label.to_owned(),
        kind: "hint",
        depth,
        expandable: false,
        expanded: false,
        status: "",
        badge: String::new(),
        dimmed: true,
    }
}

fn error_row(server: u32, message: &str, depth: i32) -> Row {
    Row {
        id: format!("err{SEP}{server}{SEP}{depth}"),
        label: message.to_owned(),
        kind: "error",
        depth,
        expandable: false,
        expanded: false,
        status: "",
        badge: String::new(),
        dimmed: false,
    }
}

/// The tree id of a server node.
#[must_use]
pub fn server_node_id(server_id: u32) -> String {
    Node::Server(server_id).id()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DbObject;
    use crate::model::{ServerDraft, ServerProfile};

    fn server(id: u32, name: &str) -> ServerProfile {
        let valid = ServerDraft {
            name: name.to_owned(),
            ..ServerDraft::default()
        }
        .validate()
        .unwrap();
        ServerProfile::from_valid(id, valid)
    }

    fn catalog() -> Catalog {
        Catalog {
            schemas: vec!["information_schema".into(), "public".into()],
            objects: vec![
                DbObject {
                    schema: "public".into(),
                    name: "customers".into(),
                    kind: ObjectKind::Table,
                },
                DbObject {
                    schema: "public".into(),
                    name: "orders".into(),
                    kind: ObjectKind::Table,
                },
                DbObject {
                    schema: "public".into(),
                    name: "v_top".into(),
                    kind: ObjectKind::View,
                },
            ],
        }
    }

    fn labels(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.label.as_str()).collect()
    }

    #[test]
    fn ids_round_trip_even_with_awkward_names() {
        let node = Node::Object {
            server: 7,
            database: "my db".into(),
            schema: "sales/eu".into(),
            name: "order:lines".into(),
            kind: ObjectKind::View,
        };
        assert_eq!(Node::parse(&node.id()), Some(node));
        assert_eq!(Node::parse("garbage"), None);
    }

    #[test]
    fn a_collapsed_tree_is_one_row_per_server() {
        let servers = [server(1, "a"), server(2, "b")];
        let rows = TreeState::new().rows(servers.iter(), "");
        assert_eq!(labels(&rows), ["a", "b"]);
    }

    #[test]
    fn opening_a_server_asks_for_its_databases_once_and_shows_loading_meanwhile() {
        let servers = [server(1, "a")];
        let mut tree = TreeState::new();
        assert_eq!(tree.toggle(&server_node_id(1)), Some(Fetch::Databases(1)));
        assert_eq!(
            labels(&tree.rows(servers.iter(), "")),
            ["a", "Loading databases…"]
        );

        tree.toggle(&server_node_id(1));
        assert_eq!(
            tree.toggle(&server_node_id(1)),
            None,
            "already loading, no second fetch"
        );
    }

    #[test]
    fn a_failed_load_shows_the_message_in_place_of_children() {
        let servers = [server(1, "a")];
        let mut tree = TreeState::new();
        tree.toggle(&server_node_id(1));
        tree.set_databases(1, Err("Connection refused".into()));
        let rows = tree.rows(servers.iter(), "");
        assert_eq!(rows[1].kind, "error");
        assert_eq!(rows[1].label, "Connection refused");
    }

    #[test]
    fn the_full_hierarchy_unfolds_level_by_level() {
        let servers = [server(1, "a")];
        let mut tree = TreeState::new();
        tree.show_system = true;
        tree.toggle(&server_node_id(1));
        tree.set_databases(1, Ok(vec!["nusadb".into()]));
        let db = Node::Database {
            server: 1,
            database: "nusadb".into(),
        }
        .id();
        assert_eq!(
            tree.toggle(&db),
            Some(Fetch::Catalog {
                server: 1,
                database: "nusadb".into()
            })
        );
        tree.set_catalog(1, "nusadb", Ok(catalog()));
        tree.toggle(
            &Node::Schema {
                server: 1,
                database: "nusadb".into(),
                schema: "public".into(),
            }
            .id(),
        );
        tree.toggle(
            &Node::Group {
                server: 1,
                database: "nusadb".into(),
                schema: "public".into(),
                kind: ObjectKind::Table,
            }
            .id(),
        );
        let rows = tree.rows(servers.iter(), "");
        assert_eq!(
            labels(&rows),
            [
                "a",
                "Databases",
                "nusadb",
                "Schemas",
                "information_schema",
                "public",
                "Tables",
                "customers",
                "orders",
                "Views",
                "Roles",
                "Server Monitor",
                "System Info"
            ]
        );
        assert!(rows[4].dimmed, "the system schema is de-emphasised");
        assert_eq!(rows[6].badge, "2");
        assert_eq!(rows[7].depth, 6);
        assert!(
            rows[7].expandable,
            "a table opens to its columns, indexes …"
        );
    }

    #[test]
    fn search_reaches_loaded_objects_and_opens_the_path_to_them() {
        let servers = [server(1, "a"), server(2, "b")];
        let mut tree = TreeState::new();
        tree.toggle(&server_node_id(1));
        tree.set_databases(1, Ok(vec!["nusadb".into()]));
        tree.toggle(
            &Node::Database {
                server: 1,
                database: "nusadb".into(),
            }
            .id(),
        );
        tree.set_catalog(1, "nusadb", Ok(catalog()));
        tree.collapse_all();

        let rows = tree.rows(servers.iter(), "ORD");
        assert_eq!(
            labels(&rows),
            [
                "a",
                "Databases",
                "nusadb",
                "Schemas",
                "public",
                "Tables",
                "orders"
            ]
        );
        assert!(rows.iter().take(6).all(|r| r.expanded));
    }

    #[test]
    fn an_opened_table_lists_its_folders_and_columns_with_type_icons() {
        use crate::backend::{ColumnDef, Constraint};
        let servers = [server(1, "a")];
        let mut tree = TreeState::new();
        tree.toggle(&server_node_id(1));
        tree.set_databases(1, Ok(vec!["nusadb".into()]));
        let db = Node::Database {
            server: 1,
            database: "nusadb".into(),
        };
        tree.toggle(&db.id());
        tree.set_catalog(1, "nusadb", Ok(catalog()));
        let orders = Node::Object {
            server: 1,
            database: "nusadb".into(),
            schema: "public".into(),
            name: "orders".into(),
            kind: ObjectKind::Table,
        };
        assert_eq!(
            tree.toggle(&orders.id()),
            Some(Fetch::Describe(orders.clone()))
        );
        let column = |name: &str, ty: &str| ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            type_spec: ty.into(),
            nullable: true,
            default: None,
            comment: None,
        };
        tree.set_details(
            &orders.id(),
            Load::Ready(ObjectInfo {
                columns: vec![column("id", "integer"), column("placed_at", "timestamp")],
                constraints: vec![Constraint {
                    name: "orders_pkey".into(),
                    kind: "PRIMARY KEY".into(),
                    columns: vec!["id".into()],
                    references: None,
                    on_update: None,
                    on_delete: None,
                    check: None,
                }],
                row_count: Some(336_000),
                ..ObjectInfo::default()
            }),
        );
        let columns = Node::Part {
            server: 1,
            database: "nusadb".into(),
            schema: "public".into(),
            name: "orders".into(),
            kind: ObjectKind::Table,
            part: "columns".into(),
        };
        tree.toggle(&columns.id());
        tree.toggle(
            &Node::Schema {
                server: 1,
                database: "nusadb".into(),
                schema: "public".into(),
            }
            .id(),
        );
        tree.toggle(
            &Node::Group {
                server: 1,
                database: "nusadb".into(),
                schema: "public".into(),
                kind: ObjectKind::Table,
            }
            .id(),
        );
        let rows = tree.rows(servers.iter(), "");
        let at = rows.iter().position(|r| r.label == "orders").unwrap();
        assert_eq!(rows[at].badge, "336K");
        assert_eq!(rows[at + 1].label, "Columns");
        assert_eq!(rows[at + 2].label, "id (integer)");
        assert_eq!(rows[at + 2].kind, "col-number");
        assert_eq!(rows[at + 2].badge, "PK");
        assert_eq!(rows[at + 3].kind, "col-time");
        assert_eq!(rows[at + 4].label, "Constraints");
        assert!(
            rows.iter()
                .any(|r| r.label == "Policies" && r.dimmed && !r.expandable)
        );
    }

    #[test]
    fn row_counts_are_short() {
        assert_eq!(compact(950), "950");
        assert_eq!(compact(336_000), "336K");
        assert_eq!(compact(2_500_000), "2.5M");
    }

    #[test]
    fn entries_that_are_objects_act_as_them() {
        let item = Node::Item {
            server: 1,
            database: "d".into(),
            schema: "public".into(),
            name: "orders".into(),
            kind: ObjectKind::Table,
            part: "references".into(),
            item: "invoices.invoices_order_fkey".into(),
        };
        assert_eq!(Node::parse(&item.id()), Some(item.clone()));
        assert!(matches!(item.stands_for(), Some(Node::Object { name, .. }) if name == "invoices"));
    }

    #[test]
    fn a_dependency_in_another_schema_opens_there() {
        let item = Node::Item {
            server: 1,
            database: "d".into(),
            schema: "s2".into(),
            kind: ObjectKind::Function,
            name: "g".into(),
            part: "dependencies".into(),
            item: ["table", "public", "tdef", "trigger tg2"].join(DEP_SEP),
        };
        let back = Node::parse(&item.id()).expect("the id reads back");
        assert!(matches!(
            back.stands_for(),
            Some(Node::Object { schema, name, kind: ObjectKind::Table, .. })
                if schema == "public" && name == "tdef"
        ));
    }

    #[test]
    fn forgetting_a_server_drops_its_subtree() {
        let servers = [server(1, "a")];
        let mut tree = TreeState::new();
        tree.toggle(&server_node_id(1));
        tree.set_databases(1, Ok(vec!["nusadb".into()]));
        tree.forget_server(1);
        assert_eq!(labels(&tree.rows(servers.iter(), "")), ["a"]);
        assert_eq!(tree.toggle(&server_node_id(1)), Some(Fetch::Databases(1)));
    }

    #[test]
    fn refresh_reloads_what_is_open() {
        let mut tree = TreeState::new();
        tree.toggle(&server_node_id(1));
        tree.set_databases(1, Ok(vec!["nusadb".into()]));
        assert_eq!(tree.refresh(), vec![Fetch::Databases(1)]);
    }
}
