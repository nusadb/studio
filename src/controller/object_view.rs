//! Object actions from the navigator's right-click menu that are not screens of their own:
//! copying a name, refreshing, and the destructive TRUNCATE and DROP, which always ask first.

use slint::{ComponentHandle, SharedString};

use super::{AppWindow, Controller, Pending, action, on_ui};
use crate::backend::{ObjectInfo, ObjectKind, StatementOutcome, quote_ident};
use crate::tree::Node;

/// The whole menu of a folder or of an entry inside an object (a column, an index …): what
/// fits that level, `-` between groups. `None` for the levels with a menu of their own.
pub(super) fn sub_menu(node: &Node) -> Option<Vec<&'static str>> {
    use action as a;
    Some(match node {
        Node::Folder { part, .. } => match part.as_str() {
            "databases" => vec![a::NEW_DATABASE, "-", a::REFRESH],
            "administer" => vec![a::MONITOR],
            "sysinfo" => vec![a::SERVER_INFO],
            "schemas" => vec![a::NEW_SCHEMA, "-", a::REFRESH],
            "roles" => vec![a::NEW_ROLE, a::SECURITY, "-", a::REFRESH],
            _ => return None,
        },
        Node::Part { part, .. } => match part.as_str() {
            "columns" => vec![a::ADD_COLUMN, a::COPY_COLUMNS, "-", a::REFRESH],
            "constraints" | "fks" | "indexes" => {
                vec![a::EDIT_STRUCTURE, a::SHOW_DDL, "-", a::REFRESH]
            },
            "triggers" => vec![a::SHOW_DDL, "-", a::REFRESH],
            "policies" => vec![a::TABLE_SECURITY, "-", a::REFRESH],
            _ => vec![a::REFRESH],
        },
        Node::Role { .. } => vec![a::SECURITY, "-", a::COPY_NAME, "-", a::DROP],
        Node::Item { .. } if node.stands_for().is_some() => return None,
        Node::Item { part, .. } => {
            let mut out = match part.as_str() {
                "columns" => vec![a::QUERY_TABLE, a::EDIT_STRUCTURE, a::RENAME],
                "triggers" => vec![a::SHOW_DDL],
                "policies" => vec![a::TABLE_SECURITY],
                _ => vec![a::EDIT_STRUCTURE, a::SHOW_DDL],
            };
            out.extend(["-", a::COPY_NAME, "-", a::DROP]);
            out
        },
        _ => return None,
    })
}

/// A navigator menu with its submenus folded in.
pub(super) struct GroupedMenu {
    /// Top-level entries in order (`-` between groups), and whether each opens a submenu.
    pub top: Vec<(String, bool)>,
    /// Submenu entries: parent label, entry.
    pub children: Vec<(String, String)>,
}

/// Fold `flat` (groups separated by `-`) into submenus: "SQL Editor" and "Create"
/// submenus first, the object's own actions, a "Tools" submenu, then copy, refresh and the
/// destructive entries. A submenu is only made of two entries or more; one stays flat, except
/// under Generate SQL, whose entries ("SELECT", "INSERT" …) read only beneath that heading.
pub(super) fn group_menu(flat: &[String]) -> GroupedMenu {
    use super::maint_view::label as m;
    use action as a;
    let families: [(&str, &[&str]); 4] = [
        (
            "SQL Editor",
            &[
                a::NEW_QUERY,
                a::QUERY_TABLE,
                a::SHOW_DDL,
                a::OPEN_DEFINITION,
            ],
        ),
        (
            "Generate SQL",
            &[
                a::GEN_SELECT,
                a::GEN_INSERT,
                a::GEN_UPDATE,
                a::GEN_DELETE,
                a::GEN_DDL,
            ],
        ),
        (
            "Create",
            &[
                a::NEW_DATABASE,
                a::NEW_SCHEMA,
                a::NEW_TABLE,
                a::NEW_VIEW,
                a::NEW_MATVIEW,
                a::NEW_SEQUENCE,
                a::NEW_FUNCTION,
                a::ADD_COLUMN,
                a::DUPLICATE,
            ],
        ),
        (
            "Tools",
            &[
                m::ANALYZE,
                m::VACUUM,
                m::REINDEX,
                m::ANALYZE_ALL,
                m::VACUUM_ALL,
                m::REINDEX_DATABASE,
                m::REINDEX_SCHEMA,
                m::CHECKPOINT,
                a::COMPARE,
                a::TRANSFER,
                a::EXPORT_DATA,
                a::EXPORT_SQL,
                a::RUN_SCRIPT,
                a::IMPORT,
                a::REFRESH_MATVIEW,
            ],
        ),
    ];
    let mut children = Vec::new();
    let mut folded: Vec<&str> = Vec::new();
    let mut made = Vec::new();
    for (parent, members) in families {
        let present: Vec<&String> = flat
            .iter()
            .filter(|l| members.contains(&l.as_str()))
            .collect();
        if present.len() >= 2 || (parent == "Generate SQL" && !present.is_empty()) {
            made.push(parent);
            for l in present {
                folded.push(l.as_str());
                children.push((parent.to_owned(), l.clone()));
            }
        }
    }
    // The flat groups, without what went into submenus.
    let mut groups: Vec<Vec<String>> = vec![Vec::new()];
    for l in flat {
        if l == "-" {
            groups.push(Vec::new());
        } else if !folded.contains(&l.as_str())
            && let Some(g) = groups.last_mut()
        {
            g.push(l.clone());
        }
    }
    groups.retain(|g| !g.is_empty());
    let mut ordered: Vec<Vec<(String, bool)>> = Vec::new();
    let head: Vec<(String, bool)> = made
        .iter()
        .filter(|p| **p != "Tools" && **p != "Generate SQL")
        .map(|p| ((*p).to_owned(), true))
        .collect();
    if !head.is_empty() {
        ordered.push(head);
    }
    let last = groups.pop();
    let mut flat_groups = groups
        .into_iter()
        .map(|g| g.into_iter().map(|l| (l, false)).collect::<Vec<_>>());
    // The object's own first group (Browse data, the default) leads; Generate SQL follows it.
    if let Some(first) = flat_groups.next() {
        ordered.push(first);
    }
    if made.contains(&"Generate SQL") {
        ordered.push(vec![("Generate SQL".to_owned(), true)]);
    }
    ordered.extend(flat_groups);
    if made.contains(&"Tools") {
        ordered.push(vec![("Tools".to_owned(), true)]);
    }
    if let Some(g) = last {
        ordered.push(g.into_iter().map(|l| (l, false)).collect());
    }
    let mut top = Vec::new();
    for g in ordered {
        if !top.is_empty() {
            top.push(("-".to_owned(), false));
        }
        top.extend(g);
    }
    GroupedMenu { top, children }
}

/// DROP for an entry inside a table, with what it removes. `info` is the table's loaded
/// description: an index that a constraint owns is removed with its constraint, because
/// NusaDB drops such an index on its own and leaves the table unable to be dropped.
fn item_drop(node: &Node, info: Option<&ObjectInfo>) -> Option<(String, String)> {
    let Node::Item {
        schema,
        name,
        part,
        item,
        ..
    } = node
    else {
        return None;
    };
    let table = format!("{}.{}", quote_ident(schema), quote_ident(name));
    let it = quote_ident(item);
    Some(match part.as_str() {
        "columns" => (
            format!("ALTER TABLE {table} DROP COLUMN {it}"),
            format!("Removes the column {item} and its values from every row."),
        ),
        "constraints" | "fks" => (
            format!("ALTER TABLE {table} DROP CONSTRAINT {it}"),
            format!("Removes the constraint {item}; the data stays."),
        ),
        "indexes" => {
            let owner = info.and_then(|info| {
                info.constraints.iter().find(|c| {
                    c.name == *item || (c.kind == "FOREIGN KEY" && item.starts_with(&c.name))
                })
            });
            match owner {
                Some(c) => (
                    format!(
                        "ALTER TABLE {table} DROP CONSTRAINT {}",
                        quote_ident(&c.name)
                    ),
                    format!(
                        "{item} belongs to the {} {}, so the constraint goes with it; the data stays.",
                        c.kind.to_lowercase(),
                        c.name
                    ),
                ),
                None => (
                    format!("DROP INDEX {}.{it}", quote_ident(schema)),
                    format!("Removes the index {item}; the data stays."),
                ),
            }
        },
        "triggers" => (
            format!("DROP TRIGGER {it} ON {table}"),
            format!("Removes the trigger {item}."),
        ),
        "policies" => (
            format!("DROP POLICY {it} ON {table}"),
            format!("Removes the policy {item}."),
        ),
        _ => return None,
    })
}

/// `name` bare when it reads the same unquoted (lower case letters, digits, `_`), quoted
/// otherwise: the starting scripts are for people to read and edit.
fn plain_ident(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain {
        name.to_owned()
    } else {
        quote_ident(name)
    }
}

/// The tab title and the starting script for a "New …" entry in schema `q` (quoted).
fn create_template(label: &str, q: &str) -> (&'static str, String) {
    match label {
        action::NEW_MATVIEW => (
            "new materialized view",
            format!(
                "CREATE MATERIALIZED VIEW {q}.new_matview AS\nSELECT *\nFROM {q}.table_name\nWHERE true;\n\n-- Fill it again later with: REFRESH MATERIALIZED VIEW {q}.new_matview;\n"
            ),
        ),
        action::NEW_SEQUENCE => (
            "new sequence",
            format!(
                "CREATE SEQUENCE {q}.new_sequence\n    START WITH 1\n    INCREMENT BY 1;\n\n-- Next value: SELECT nextval('{q}.new_sequence');\n"
            ),
        ),
        action::NEW_FUNCTION => (
            "new function",
            format!(
                "CREATE FUNCTION {q}.new_function(x integer)\nRETURNS integer\nLANGUAGE sql\nAS $$\n    SELECT x + 1\n$$;\n"
            ),
        ),
        _ => (
            "new view",
            format!("CREATE VIEW {q}.new_view AS\nSELECT *\nFROM {q}.table_name\nWHERE true;\n"),
        ),
    }
}

/// Creating and reshaping entries, shown with the object's own actions at the top of the menu.
pub(super) fn creating(node: &Node) -> Vec<&'static str> {
    match node {
        Node::Server(_) => vec![action::NEW_DATABASE],
        Node::Database { .. } => vec![action::NEW_SCHEMA],
        // Materialized views are only made in public: NusaDB does not take another schema on
        // that statement yet. Functions go in any schema from 0.1.0-beta.21 on.
        Node::Schema { schema, .. } if schema == "public" => vec![
            action::NEW_VIEW,
            action::NEW_MATVIEW,
            action::NEW_SEQUENCE,
            action::NEW_FUNCTION,
        ],
        Node::Schema { .. } => vec![action::NEW_VIEW, action::NEW_SEQUENCE, action::NEW_FUNCTION],
        // A folder offers to make one more of what it holds.
        Node::Group { kind, schema, .. } => match kind {
            ObjectKind::View => vec![action::NEW_VIEW],
            ObjectKind::Sequence => vec![action::NEW_SEQUENCE],
            ObjectKind::MaterializedView if schema == "public" => vec![action::NEW_MATVIEW],
            ObjectKind::Function => vec![action::NEW_FUNCTION],
            _ => Vec::new(),
        },
        // NusaDB renames tables, materialized views and (from 0.1.0-beta.25) views; a sequence
        // keeps the name it was created with.
        Node::Object { kind, .. } if *kind == ObjectKind::Table => {
            vec![action::RENAME, action::DUPLICATE]
        },
        Node::Object {
            kind: ObjectKind::MaterializedView | ObjectKind::View,
            ..
        } => {
            vec![action::RENAME]
        },
        _ => Vec::new(),
    }
}

/// The entries at the bottom of the menu: copy the name, refresh, then the destructive ones.
pub(super) fn offered(node: &Node) -> Vec<&'static str> {
    match node {
        Node::Object { kind, .. } => {
            let mut out = vec![action::COPY_NAME, action::REFRESH];
            if *kind == ObjectKind::Table {
                out.push(action::TRUNCATE);
            }
            if drop_noun(*kind).is_some() {
                out.push(action::DROP);
            }
            out
        },
        Node::Server(_) => vec![action::COPY_NAME, action::REFRESH, action::REMOVE_SERVER],
        Node::Database { .. } | Node::Schema { .. } => vec![
            action::EXPORT_SQL,
            action::RUN_SCRIPT,
            action::COPY_NAME,
            action::REFRESH,
            action::DROP,
        ],
        Node::Group { .. } => vec![action::REFRESH],
        Node::Folder { .. } | Node::Role { .. } | Node::Part { .. } | Node::Item { .. } => {
            Vec::new()
        },
    }
}

/// What the name dialog is asking for.
#[derive(Debug, Clone)]
pub(super) enum Prompt {
    NewDatabase(u32),
    NewSchema(u32, String),
    NewRole(u32, String),
    /// `ALTER ROLE … RENAME TO` (0.1.0-beta.25 on), from the Security screen: server,
    /// database, the role's name.
    RenameRole(u32, String, String),
    RenameTable(Node),
    /// A query tab's title.
    RenameTab(u32),
    Duplicate(Node),
    /// Save the editor's SQL to favourites under a name.
    Favourite(String),
    /// Ctrl+G: move the editor's caret to a line.
    GoToLine,
    /// A query parameter: the script, every name in it, the values given so far.
    Param {
        statements: Vec<String>,
        names: Vec<String>,
        values: Vec<(String, String)>,
    },
}

/// What DROP calls the object, for the kinds Studio offers to drop.
fn drop_noun(kind: ObjectKind) -> Option<&'static str> {
    match kind {
        ObjectKind::Table => Some("TABLE"),
        ObjectKind::View => Some("VIEW"),
        ObjectKind::MaterializedView => Some("MATERIALIZED VIEW"),
        ObjectKind::Sequence => Some("SEQUENCE"),
        ObjectKind::Function => Some("FUNCTION"),
    }
}

/// The name as it would be written in SQL: quoted where it must be, with its schema.
/// Materialized views go bare: NusaDB refuses a qualifier on them.
fn sql_name(kind: ObjectKind, schema: &str, name: &str) -> String {
    if kind == ObjectKind::MaterializedView {
        quote_ident(name)
    } else {
        format!("{}.{}", quote_ident(schema), quote_ident(name))
    }
}

impl Controller {
    /// Run an action of this module; `false` when `label` is not one.
    pub(super) fn object_action(&self, window: &AppWindow, node: &Node, label: &str) -> bool {
        match label {
            action::COPY_NAME => {
                let text = match node {
                    Node::Object {
                        schema, name, kind, ..
                    } => sql_name(*kind, schema, name),
                    Node::Schema { schema, .. } => quote_ident(schema),
                    Node::Database { database, .. } => quote_ident(database),
                    Node::Server { .. } => self
                        .store
                        .borrow()
                        .get(node.server())
                        .map(|p| p.name.clone())
                        .unwrap_or_default(),
                    Node::Item { item, .. } => quote_ident(item),
                    Node::Role { role, .. } => quote_ident(role),
                    Node::Group { .. } | Node::Folder { .. } | Node::Part { .. } => return true,
                };
                window.invoke_copy_text(text.as_str().into());
                self.toast(window, &format!("Copied {text}"), false);
            },
            action::REFRESH => self.refresh_tree(window),
            action::EXPORT_SQL => self.dump_start(window, node),
            action::RUN_SCRIPT => {
                let target = node.database().map(|d| (node.server(), d.to_owned()));
                self.script_pick(window, target);
            },
            action::TRUNCATE | action::DROP => self.object_destroy(window, node, label),
            action::NEW_DATABASE => self.prompt_open(
                window,
                Prompt::NewDatabase(node.server()),
                "New database",
                "A separate database on this server; connect to it by name.",
                "",
                "",
                "Create",
            ),
            action::NEW_ROLE => {
                let Some(db) = node.database() else {
                    return true;
                };
                self.prompt_open(
                    window,
                    Prompt::NewRole(node.server(), db.to_owned()),
                    "New role",
                    &format!("In {db}. Passwords are set in the server's --auth-user list."),
                    "",
                    "Can log in",
                    "Create",
                );
            },
            action::NEW_SCHEMA => {
                let Some(db) = node.database() else {
                    return true;
                };
                self.prompt_open(
                    window,
                    Prompt::NewSchema(node.server(), db.to_owned()),
                    "New schema",
                    &format!("In {db}."),
                    "",
                    "",
                    "Create",
                );
            },
            action::NEW_VIEW
            | action::NEW_MATVIEW
            | action::NEW_SEQUENCE
            | action::NEW_FUNCTION => {
                if let Node::Schema {
                    server,
                    database,
                    schema,
                }
                | Node::Group {
                    server,
                    database,
                    schema,
                    ..
                } = node
                {
                    self.set_target(*server, database);
                    let (title, sql) = create_template(label, &plain_ident(schema));
                    self.new_tab(window, Some(title), &sql);
                    window.set_screen("workspace".into());
                    self.publish(window);
                }
            },
            action::RENAME => {
                if let Node::Item {
                    part, item, name, ..
                } = node
                    && part == "columns"
                {
                    self.prompt_open(
                        window,
                        Prompt::RenameTable(node.clone()),
                        &format!("Rename column {item}"),
                        &format!("Indexes and constraints on {name} follow the column; queries and views that name it do not."),
                        item,
                        "",
                        "Rename",
                    );
                } else if let Node::Object { name, kind, .. } = node {
                    self.prompt_open(
                        window,
                        Prompt::RenameTable(node.clone()),
                        &format!("Rename {name}"),
                        if *kind == ObjectKind::View {
                            "Its grants follow the view; queries and views that name it do not."
                        } else {
                            "Indexes, constraints, triggers and grants follow the table."
                        },
                        name,
                        "",
                        "Rename",
                    );
                }
            },
            action::DUPLICATE => {
                if let Node::Object { name, .. } = node {
                    self.prompt_open(
                        window,
                        Prompt::Duplicate(node.clone()),
                        &format!("Duplicate {name}"),
                        "Same columns, defaults, constraints and indexes.",
                        &format!("{name}_copy"),
                        "Copy the rows too",
                        "Duplicate",
                    );
                }
            },
            _ => return false,
        }
        true
    }

    fn object_destroy(&self, window: &AppWindow, node: &Node, label: &str) {
        let info = self.tree.borrow().info(&node.owner().id()).cloned();
        if let Some((statement, reason)) = item_drop(node, info.as_ref()) {
            let item = match node {
                Node::Item { item, .. } => item.clone(),
                _ => String::new(),
            };
            self.ask(
                window,
                Pending::Destroy(node.clone(), statement.clone()),
                &format!("Drop {item}?"),
                &[reason, statement],
                "Drop",
            );
            return;
        }
        match node {
            Node::Role { role, .. } => {
                let statement = format!("DROP ROLE {}", quote_ident(role));
                self.ask(
                    window,
                    Pending::Destroy(node.clone(), statement.clone()),
                    &format!("Drop the role {role}?"),
                    &[
                        "Removes the role and the privileges granted to it. Tables and rows stay."
                            .to_owned(),
                        statement,
                    ],
                    "Drop role",
                );
                return;
            },
            Node::Database { database, .. } => {
                let statement = format!("DROP DATABASE {}", quote_ident(database));
                self.ask(
                    window,
                    Pending::Destroy(node.clone(), statement.clone()),
                    &format!("Drop the database {database}?"),
                    &[
                        "Removes the database with every table and row in it.".to_owned(),
                        statement,
                    ],
                    "Drop database",
                );
                return;
            },
            Node::Schema { schema, .. } => {
                let statement = format!("DROP SCHEMA {} CASCADE", quote_ident(schema));
                self.ask(
                    window,
                    Pending::Destroy(node.clone(), statement.clone()),
                    &format!("Drop the schema {schema}?"),
                    &[
                        "Removes the schema and every table, view and sequence in it.".to_owned(),
                        statement,
                    ],
                    "Drop schema",
                );
                return;
            },
            _ => {},
        }
        let Node::Object {
            server,
            database,
            schema,
            name,
            kind,
        } = node
        else {
            return;
        };
        let target = sql_name(*kind, schema, name);
        let (statement, title, reason, accept) = if label == action::TRUNCATE {
            (
                format!("TRUNCATE {target}"),
                format!("Empty {name}?"),
                "Deletes every row. The table and its structure stay.".to_owned(),
                "Truncate",
            )
        } else {
            let Some(mut noun) = drop_noun(*kind) else {
                return;
            };
            // Procedures sit with functions in the navigator but are dropped as what they are.
            let procedure = self.tree.borrow().info(&node.id()).is_some_and(|i| {
                i.details
                    .iter()
                    .any(|(l, v)| l == "Kind" && v == "procedure")
            });
            if procedure {
                noun = "PROCEDURE";
            }
            (
                format!("DROP {noun} {target}"),
                format!("Drop {name}?"),
                if *kind == ObjectKind::Table {
                    "Removes the table and every row in it.".to_owned()
                } else if procedure {
                    "Removes the procedure.".to_owned()
                } else {
                    format!("Removes the {}.", kind.noun().to_lowercase())
                },
                "Drop",
            )
        };
        let production = self
            .store
            .borrow()
            .get(*server)
            .is_some_and(|p| p.environment == crate::model::Environment::Prod);
        let mut reasons = vec![reason, statement.clone()];
        if production {
            reasons.insert(0, format!("{database} is on a production server."));
        }
        self.ask(
            window,
            Pending::Destroy(node.clone(), statement),
            &title,
            &reasons,
            accept,
        );
    }

    /// The confirmed TRUNCATE or DROP.
    pub(super) fn object_destroy_confirmed(
        &self,
        window: &AppWindow,
        node: &Node,
        statement: &str,
    ) {
        // A database is dropped from another one: a session cannot drop the database it is in.
        let via = match node {
            Node::Database { server, database } => self.other_database(*server, database),
            _ => node.database().map(str::to_owned),
        };
        let Some(target) = via.and_then(|db| self.target_for(node.server(), &db)) else {
            self.toast(
                window,
                "No other database to connect through for this.",
                true,
            );
            return;
        };
        let weak = window.as_weak();
        let node = node.clone();
        let dropping = !statement.starts_with("TRUNCATE");
        let statement = statement.to_owned();
        self.backend.run(
            target,
            vec![statement.clone()],
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    let refused = match &result {
                        Ok(r) => r.failure().and_then(|f| match &f.outcome {
                            StatementOutcome::Failed { code, message } => {
                                Some((code.clone(), message.clone()))
                            },
                            StatementOutcome::Done { .. } => None,
                        }),
                        Err(_) => None,
                    };
                    // A table that others reference empties only with them: offer that, as a
                    // second question that names it, instead of a dead end.
                    if !dropping
                        && !statement_cascades(&statement)
                        && let Some((code, message)) = &refused
                        && truncate_needs_cascade(code.as_deref(), message)
                    {
                        let cascade = format!("{statement} CASCADE");
                        let shown = match &node {
                            Node::Object { name, .. } => name.clone(),
                            _ => String::new(),
                        };
                        c.ask(
                            w,
                            Pending::Destroy(node.clone(), cascade.clone()),
                            &format!("Empty {shown} and the tables that reference it?"),
                            &[
                                message.clone(),
                                "CASCADE also deletes every row of each table whose foreign key \
                                 points at it, and of the tables that point at those."
                                    .to_owned(),
                                cascade,
                            ],
                            "Truncate all",
                        );
                        return;
                    }
                    let failure = match &result {
                        Err(m) => Some(m.clone()),
                        Ok(r) => r.failure().map(|f| match &f.outcome {
                            StatementOutcome::Failed { code, message } => {
                                super::explain(code.as_deref(), message)
                            },
                            StatementOutcome::Done { .. } => String::new(),
                        }),
                    };
                    let name = match &node {
                        Node::Item { item, .. } => item.clone(),
                        Node::Object { name, .. } => name.clone(),
                        Node::Schema { schema, .. } => schema.clone(),
                        Node::Database { database, .. } => database.clone(),
                        Node::Role { role, .. } => role.clone(),
                        _ => String::new(),
                    };
                    if let Some(message) = failure {
                        c.toast(w, &message, true);
                        return;
                    }
                    c.toast(
                        w,
                        &if dropping {
                            format!("Dropped {name}")
                        } else {
                            format!("Emptied {name}")
                        },
                        false,
                    );
                    c.info.borrow_mut().remove(&node.id());
                    if let Node::Database { server, database } = &node
                        && c.target
                            .borrow()
                            .as_ref()
                            .is_some_and(|(s, d)| s == server && d == database)
                    {
                        c.target.replace(None);
                        c.publish_target(w);
                    }
                    if dropping {
                        // Its page would show an object that no longer exists.
                        if w.get_data_page_id().as_str() == node.id() {
                            w.set_screen("workspace".into());
                        }
                    } else if w.get_data_page_id().as_str() == node.id() {
                        c.load_data(w);
                    }
                    // Row counts in the navigator are stale after a TRUNCATE too, of every table
                    // a CASCADE emptied.
                    c.refresh_tree(w);
                });
            }),
        );
    }
}

/// Whether a TRUNCATE already says CASCADE.
fn statement_cascades(statement: &str) -> bool {
    statement
        .trim_end()
        .to_ascii_uppercase()
        .ends_with(" CASCADE")
}

/// Whether a refused TRUNCATE failed only because another table references this one: `0A000`
/// from 0.1.0-beta.26, `23503` before.
fn truncate_needs_cascade(code: Option<&str>, message: &str) -> bool {
    matches!(code, Some("0A000" | "23503")) && message.contains("referenc")
}

impl Controller {
    /// A database on `server` other than `not`: the server's own default if it differs,
    /// otherwise the first other one the navigator knows.
    fn other_database(&self, server: u32, not: &str) -> Option<String> {
        let default = self
            .store
            .borrow()
            .get(server)
            .map(|p| p.params.database.clone());
        if let Some(d) = default.filter(|d| d != not) {
            return Some(d);
        }
        self.tree
            .borrow()
            .databases(server)
            .and_then(|all| all.iter().find(|d| *d != not).cloned())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prompt_open(
        &self,
        window: &AppWindow,
        prompt: Prompt,
        title: &str,
        subtitle: &str,
        value: &str,
        check: &str,
        accept: &str,
    ) {
        window.set_prompt_label(
            match prompt {
                Prompt::Param { .. } => "Value",
                Prompt::GoToLine => "Line",
                _ => "Name",
            }
            .into(),
        );
        self.prompt.replace(Some(prompt));
        window.set_prompt_title(title.into());
        window.set_prompt_subtitle(subtitle.into());
        window.set_prompt_value(value.into());
        window.set_prompt_check_label(check.into());
        window.set_prompt_checked(false);
        window.set_prompt_accept_label(accept.into());
        window.set_prompt_error(SharedString::new());
        window.set_prompt_open(true);
    }

    /// Ask for a name, then keep the editor's SQL in favourites.
    pub(super) fn favourite_save(&self, window: &AppWindow) {
        let sql = self.sql.borrow().trim().to_owned();
        if sql.is_empty() {
            self.toast(window, "The editor is empty.", true);
            return;
        }
        let title = self
            .tabs
            .borrow()
            .iter()
            .find(|t| t.id == self.active_tab.get())
            .map(|t| t.title.clone())
            .unwrap_or_default();
        self.prompt_open(
            window,
            Prompt::Favourite(sql),
            "Save to favourites",
            "Open it again from the search box (Ctrl+K). A name that exists already is replaced.",
            &title,
            "",
            "Save",
        );
    }

    /// Ask for the next query parameter, or run the script once every one has a value.
    pub(super) fn ask_params(
        &self,
        window: &AppWindow,
        statements: Vec<String>,
        names: Vec<String>,
        values: Vec<(String, String)>,
    ) {
        if values.len() >= names.len() {
            let bound: Vec<String> = statements
                .iter()
                .map(|s| crate::params::bind(s, &values))
                .collect();
            self.run_checked(window, bound);
            return;
        }
        let name = names[values.len()].clone();
        let last = self
            .param_values
            .borrow()
            .get(&name)
            .cloned()
            .unwrap_or_default();
        let values_left = names.len() - values.len();
        let step = if names.len() > 1 {
            format!(" ({} of {})", values.len() + 1, names.len())
        } else {
            String::new()
        };
        self.prompt_open(
            window,
            Prompt::Param {
                statements,
                names,
                values,
            },
            &format!("Value for :{name}{step}"),
            "Numbers, NULL, true and false go in as they are; other text is quoted for you.",
            &last,
            "",
            if values_left > 1 { "Next" } else { "Run" },
        );
    }

    pub(super) fn prompt_cancel(&self, window: &AppWindow) {
        self.prompt.replace(None);
        window.set_prompt_open(false);
    }

    /// Run what the name dialog asked for; on failure the dialog stays open with the reason.
    pub(super) fn prompt_accept(&self, window: &AppWindow) {
        let Some(prompt) = self.prompt.borrow().clone() else {
            return;
        };
        if matches!(prompt, Prompt::GoToLine) {
            let value = window.get_prompt_value();
            let mut parts = value.trim().splitn(2, [':', ',']);
            let line = parts.next().and_then(|l| l.trim().parse::<usize>().ok());
            let col = parts.next().and_then(|c| c.trim().parse::<usize>().ok());
            let Some(line) = line.filter(|l| *l > 0) else {
                window.set_prompt_error("Type a line number, or line:column.".into());
                return;
            };
            self.prompt.replace(None);
            window.global::<crate::ui::EditorFocus>().set_wanted(true);
            window.set_prompt_open(false);
            let at = {
                let text = self.sql.borrow();
                let start = crate::editing::line_offset(&text, line);
                let line_end = text[start..].find('\n').map_or(text.len(), |i| start + i);
                let col = col.unwrap_or(1).saturating_sub(1);
                text[start..line_end]
                    .char_indices()
                    .nth(col)
                    .map_or(line_end, |(i, _)| start + i)
            };
            self.move_caret_with(window, at, None, true);
            return;
        }
        if let Prompt::RenameTab(id) = prompt {
            let title = window.get_prompt_value().to_string();
            if title.trim().is_empty() {
                window.set_prompt_error("Give it a name.".into());
                return;
            }
            self.prompt.replace(None);
            window.set_prompt_open(false);
            self.tab_rename(window, id, &title);
            return;
        }
        if let Prompt::Favourite(sql) = &prompt {
            let name = window.get_prompt_value().trim().to_owned();
            if name.is_empty() {
                window.set_prompt_error("Give it a name.".into());
                return;
            }
            self.prompt.replace(None);
            window.set_prompt_open(false);
            self.favourite_add(window, &name, sql);
            return;
        }
        if let Prompt::Param {
            statements,
            names,
            mut values,
        } = prompt
        {
            let value = window.get_prompt_value().to_string();
            let name = names[values.len()].clone();
            self.param_values
                .borrow_mut()
                .insert(name.clone(), value.clone());
            values.push((name, value));
            self.prompt.replace(None);
            window.set_prompt_open(false);
            self.ask_params(window, statements, names, values);
            return;
        }
        let value = window.get_prompt_value().trim().to_owned();
        if value.is_empty() {
            window.set_prompt_error("Give it a name.".into());
            return;
        }
        let with_rows = window.get_prompt_checked();
        let name = quote_ident(&value);
        let renames_role = matches!(prompt, Prompt::RenameRole(..));
        // A renamed object whose page is open: the page follows it to the new name.
        let renamed = match &prompt {
            Prompt::RenameTable(node @ Node::Object { .. }) => Some(node.clone()),
            _ => None,
        };
        let (server, database, statements, done) = match &prompt {
            Prompt::RenameRole(server, database, old) => {
                // Roles are kept in lower case, as the Security screen makes them.
                let value = value.to_lowercase();
                if value == *old {
                    return self.prompt_cancel(window);
                }
                (
                    *server,
                    database.clone(),
                    vec![format!(
                        "ALTER ROLE {} RENAME TO {}",
                        quote_ident(old),
                        quote_ident(&value)
                    )],
                    format!("Renamed the role {old} to {value}"),
                )
            },
            Prompt::NewDatabase(server) => {
                let Some(via) = self
                    .store
                    .borrow()
                    .get(*server)
                    .map(|p| p.params.database.clone())
                else {
                    return;
                };
                (
                    *server,
                    via,
                    vec![format!("CREATE DATABASE {name}")],
                    format!("Created the database {value}"),
                )
            },
            Prompt::NewSchema(server, database) => (
                *server,
                database.clone(),
                vec![format!("CREATE SCHEMA {name}")],
                format!("Created the schema {value}"),
            ),
            Prompt::NewRole(server, database) => (
                *server,
                database.clone(),
                vec![if with_rows {
                    format!("CREATE ROLE {name} LOGIN")
                } else {
                    format!("CREATE ROLE {name}")
                }],
                format!("Created the role {value}"),
            ),
            Prompt::RenameTable(Node::Object {
                server,
                database,
                schema,
                name: old,
                kind,
            }) => {
                if value == *old {
                    return self.prompt_cancel(window);
                }
                (
                    *server,
                    database.clone(),
                    vec![format!(
                        "ALTER {} {}.{} RENAME TO {name}",
                        match kind {
                            ObjectKind::MaterializedView => "MATERIALIZED VIEW",
                            ObjectKind::View => "VIEW",
                            _ => "TABLE",
                        },
                        quote_ident(schema),
                        quote_ident(old)
                    )],
                    format!("Renamed {old} to {value}"),
                )
            },
            Prompt::RenameTable(Node::Item {
                server,
                database,
                schema,
                name: table,
                item: old,
                ..
            }) => {
                if value == *old {
                    return self.prompt_cancel(window);
                }
                (
                    *server,
                    database.clone(),
                    vec![format!(
                        "ALTER TABLE {}.{} RENAME COLUMN {} TO {name}",
                        quote_ident(schema),
                        quote_ident(table),
                        quote_ident(old)
                    )],
                    format!("Renamed the column {old} to {value}"),
                )
            },
            Prompt::Duplicate(Node::Object {
                server,
                database,
                schema,
                name: old,
                ..
            }) => {
                let from = format!("{}.{}", quote_ident(schema), quote_ident(old));
                let to = format!("{}.{name}", quote_ident(schema));
                let mut sql = vec![
                    "BEGIN".to_owned(),
                    format!("CREATE TABLE {to} (LIKE {from} INCLUDING ALL)"),
                ];
                if with_rows {
                    sql.push(format!("INSERT INTO {to} SELECT * FROM {from}"));
                }
                sql.push("COMMIT".to_owned());
                (
                    *server,
                    database.clone(),
                    sql,
                    format!("Created {value} from {old}"),
                )
            },
            _ => return,
        };
        let Some(target) = self.target_for(server, &database) else {
            return;
        };
        // Unquoted names fold to lower case on the server.
        let new_name = value.to_lowercase();
        // A renamed object keeps the name as typed: it is quoted.
        let typed = value.clone();
        let weak = window.as_weak();
        let rollback = target.clone();
        let opened_txn = statements.first().is_some_and(|s| s == "BEGIN");
        self.backend.run(
            target,
            statements,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    let failure = match &result {
                        Err(m) => Some(m.clone()),
                        Ok(r) => r.failure().map(|f| match &f.outcome {
                            StatementOutcome::Failed { code, message } => {
                                super::explain(code.as_deref(), message)
                            },
                            StatementOutcome::Done { .. } => String::new(),
                        }),
                    };
                    if let Some(message) = failure {
                        if opened_txn {
                            c.backend
                                .run(rollback, vec!["ROLLBACK".to_owned()], Box::new(|_| {}));
                        }
                        // NusaDB before 0.1.0-beta.19 copies constraint names verbatim on LIKE.
                        let message = match clashing_index(&message) {
                            Some(index) if done.starts_with("Created ") => {
                                if index.starts_with(&format!("{new_name}_")) {
                                    format!(
                                        "Another table already has an index named {index}. \
                                         Pick a different name."
                                    )
                                } else {
                                    format!(
                                        "NusaDB copies the index name {index}, which already \
                                         exists. Open the DDL in the editor, rename it there and \
                                         run it."
                                    )
                                }
                            },
                            _ => message,
                        };
                        w.set_prompt_error(message.into());
                        return;
                    }
                    c.prompt_cancel(w);
                    c.toast(w, &done, false);
                    c.refresh_tree(w);
                    if renames_role {
                        c.security_reload_as(w, &new_name);
                    }
                    if let Some(Node::Object {
                        server,
                        database,
                        schema,
                        kind,
                        ..
                    }) = renamed
                        .as_ref()
                        .filter(|old| c.page.borrow().as_ref().is_some_and(|p| p.id() == old.id()))
                    {
                        let now = Node::Object {
                            server: *server,
                            database: database.clone(),
                            schema: schema.clone(),
                            name: typed.clone(),
                            kind: *kind,
                        };
                        let tab = w.get_data_tab().to_string();
                        c.open_object(w, &now, &tab);
                    }
                });
            }),
        );
    }
}

/// The index named in an "index … already exists" error, if that is the error.
fn clashing_index(message: &str) -> Option<String> {
    let rest = message.split("index ").nth(1)?;
    let name = rest
        .strip_suffix(" already exists")
        .or_else(|| rest.find(" already exists").map(|at| &rest[..at]))?;
    Some(name.trim_matches('"').to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_truncate_refused_for_a_reference_offers_cascade_once() {
        let beta26 = "cannot truncate a table referenced in a foreign key constraint";
        assert!(super::truncate_needs_cascade(Some("0A000"), beta26));
        let older = "cannot truncate \"p\": table \"c\" references it";
        assert!(super::truncate_needs_cascade(Some("23503"), older));
        assert!(!super::truncate_needs_cascade(
            Some("42501"),
            "permission denied"
        ));
        assert!(!super::truncate_needs_cascade(
            Some("0A000"),
            "not supported here"
        ));
        assert!(super::statement_cascades("TRUNCATE \"p\" CASCADE"));
        assert!(!super::statement_cascades("TRUNCATE \"p\""));
    }

    #[test]
    fn an_index_a_constraint_owns_is_dropped_with_the_constraint() {
        use super::item_drop;
        use crate::backend::{Constraint, ObjectInfo, ObjectKind};
        use crate::tree::Node;
        let index = |item: &str| Node::Item {
            server: 1,
            database: "db".into(),
            schema: "public".into(),
            name: "orders".into(),
            kind: ObjectKind::Table,
            part: "indexes".into(),
            item: item.into(),
        };
        let info = ObjectInfo {
            constraints: vec![Constraint {
                name: "orders_pkey".into(),
                kind: "PRIMARY KEY".into(),
                columns: vec!["id".into()],
                references: None,
                on_update: None,
                on_delete: None,
                check: None,
            }],
            ..ObjectInfo::default()
        };
        let (sql, why) = item_drop(&index("orders_pkey"), Some(&info)).unwrap();
        assert_eq!(
            sql,
            "ALTER TABLE \"public\".\"orders\" DROP CONSTRAINT \"orders_pkey\""
        );
        assert!(why.contains("primary key"));
        let (sql, _) = item_drop(&index("ix_amount"), Some(&info)).unwrap();
        assert_eq!(sql, "DROP INDEX \"public\".\"ix_amount\"");
    }
    #[test]
    fn each_new_entry_starts_its_own_script() {
        use super::{action, create_template, plain_ident};
        assert_eq!(plain_ident("public"), "public");
        assert_eq!(plain_ident("Sales"), "\"Sales\"");
        assert_eq!(plain_ident("2024"), "\"2024\"");
        let (title, sql) = create_template(action::NEW_SEQUENCE, "audit");
        assert_eq!(title, "new sequence");
        assert!(sql.starts_with("CREATE SEQUENCE audit.new_sequence"));
        assert!(
            create_template(action::NEW_FUNCTION, "public")
                .1
                .contains("LANGUAGE sql")
        );
        assert!(
            create_template(action::NEW_MATVIEW, "public")
                .1
                .starts_with("CREATE MATERIALIZED VIEW public.new_matview")
        );
        assert!(
            create_template(action::NEW_VIEW, "s")
                .1
                .starts_with("CREATE VIEW s.new_view")
        );
    }

    use super::clashing_index;

    #[test]
    fn index_clash_is_recognised() {
        assert_eq!(
            clashing_index("constraint violation: index zz_b_pkey already exists").as_deref(),
            Some("zz_b_pkey")
        );
        assert_eq!(clashing_index("table not found: x"), None);
    }
}

#[cfg(test)]
mod menu_tests {
    use super::group_menu;

    fn flat(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_database_menu_folds_into_sql_editor_create_and_tools() {
        let menu = flat(&[
            "New query here",
            "New table…",
            "ER diagram",
            "-",
            "New schema…",
            "-",
            "Analyze all tables",
            "Vacuum all tables",
            "-",
            "Export as SQL…",
            "Copy name",
            "Refresh",
            "Drop…",
        ]);
        let g = group_menu(&menu);
        let top: Vec<&str> = g.top.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            top,
            [
                "Create",
                "-",
                "New query here",
                "ER diagram",
                "-",
                "Tools",
                "-",
                "Copy name",
                "Refresh",
                "Drop…"
            ]
        );
        assert!(g.top[0].1, "Create opens a submenu");
        assert!(
            g.children
                .iter()
                .any(|(p, l)| p == "Tools" && l == "Export as SQL…")
        );
        assert_eq!(g.children.iter().filter(|(p, _)| p == "Create").count(), 2);
    }

    #[test]
    fn a_single_entry_stays_flat() {
        let g = group_menu(&flat(&["Browse data", "Query in editor", "-", "Copy name"]));
        assert!(g.children.is_empty());
        assert_eq!(g.top.len(), 4);
    }
}
