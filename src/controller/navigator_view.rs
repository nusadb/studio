//! The navigator tree: expanding, selecting and opening nodes, and the inspector actions.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Controller {
    // ── Navigator ───────────────────────────────────────────────────────────

    pub(super) fn toggle_node(&self, window: &AppWindow, id: &str) {
        let fetch = self.tree.borrow_mut().toggle(id);
        if let Some(fetch) = fetch {
            self.dispatch(window, fetch);
        }
        self.publish(window);
    }

    /// Keyboard in the navigator: move, open/close, or open the selected row.
    pub(super) fn tree_key(&self, window: &AppWindow, key: &str) {
        // Menu shortcuts: run the entry if the selected row's menu has it.
        let wanted: &[&str] = match key {
            "rename" => &[action::RENAME],
            "edit" => &[action::EDIT, action::EDIT_STRUCTURE],
            "refresh" => &[action::REFRESH],
            "delete" => &[action::DROP, action::REMOVE_SERVER],
            "copy" => &[action::COPY_NAME],
            _ => &[],
        };
        if !wanted.is_empty() {
            let found = self
                .menu_all
                .borrow()
                .iter()
                .find(|a| wanted.contains(&a.as_str()))
                .cloned();
            match found {
                Some(label) => self.inspector_action(window, &label),
                None if key == "refresh" => self.refresh_tree(window),
                None => {},
            }
            return;
        }
        let rows: Vec<TreeRow> = (0..self.tree_model.row_count())
            .filter_map(|i| self.tree_model.row_data(i))
            .filter(|r| r.kind != "hint" && r.kind != "fact" && !r.id.starts_with("sfold"))
            .collect();
        if rows.is_empty() {
            return;
        }
        let current = window.get_selected_node();
        let at = rows.iter().position(|r| r.id == current);
        let target = match (key, at) {
            (_, None) => Some(0),
            ("up", Some(i)) => i.checked_sub(1),
            ("down", Some(i)) => (i + 1 < rows.len()).then_some(i + 1),
            ("right", Some(i)) if rows[i].expandable && !rows[i].expanded => {
                self.toggle_node(window, rows[i].id.as_str());
                None
            },
            ("right", Some(i)) => (i + 1 < rows.len() && rows[i].expanded).then_some(i + 1),
            ("left", Some(i)) if rows[i].expanded => {
                self.toggle_node(window, rows[i].id.as_str());
                None
            },
            // Left on a closed row goes to its parent: the nearest row above, one level up.
            ("left", Some(i)) => rows[..i].iter().rposition(|r| r.depth < rows[i].depth),
            ("enter", Some(i)) => {
                self.open_node(window, rows[i].id.as_str());
                None
            },
            _ => None,
        };
        if let Some(i) = target {
            self.select_node(window, rows[i].id.as_str());
        }
    }

    pub(super) fn select_node(&self, window: &AppWindow, id: &str) {
        let id = id.strip_prefix(PIN_PREFIX).unwrap_or(id);
        let Some(node) = Node::parse(id).or_else(|| error_row_server(id).map(Node::Server)) else {
            return;
        };
        match &node {
            // Picking a server only selects it: the connection form is filled by Edit, so a
            // later "New server" never starts from that server's details (or its password).
            Node::Object { .. } => self.load_info(window, &node),
            Node::Part { .. } | Node::Item { .. } => {
                self.load_info(window, &node.stands_for().unwrap_or_else(|| node.owner()));
            },
            _ => {},
        }
        // Clicking anything inside a database points the editor at that database.
        if let Some(database) = node.database() {
            self.set_target(node.server(), database);
        }
        self.selection.replace(Some(node));
        self.publish(window);
    }

    /// Point the editor at `(server, database)`.
    pub(super) fn set_target(&self, server: u32, database: &str) {
        let same = self
            .target
            .borrow()
            .as_ref()
            .is_some_and(|(s, d)| *s == server && d == database);
        if !same {
            self.target.replace(Some((server, database.to_owned())));
            // Each database has its own session, so the transaction state is that session's;
            // a fresh target starts idle until it runs something.
            self.txn.set(TxnState::Idle);
        }
    }

    /// Double-click: open a table's rows, or open/close anything else.
    pub(super) fn open_node(&self, window: &AppWindow, id: &str) {
        let id = id.strip_prefix(PIN_PREFIX).unwrap_or(id);
        // A server folder opens and closes.
        if id.starts_with("sfold") {
            self.toggle_node(window, id);
            return;
        }
        let parsed = Node::parse(id);
        // Entries that stand for an object open it; the others open their page of the object.
        if let Some(node) = parsed.as_ref().and_then(Node::stands_for) {
            self.open_node(window, &node.id());
            return;
        }
        match &parsed {
            Some(Node::Folder { part, .. }) if part == "administer" => {
                window.set_screen("monitor".into());
                self.monitor_follow(window);
                return;
            },
            Some(Node::Folder { part, .. }) if part == "sysinfo" => {
                self.inspector_action(window, action::SERVER_INFO);
                return;
            },
            Some(Node::Role { .. }) => {
                self.select_node(window, id);
                self.inspector_action(window, action::SECURITY);
                return;
            },
            Some(node @ Node::Item { part, .. }) => {
                let page = match part.as_str() {
                    "fks" => "constraints",
                    "columns" | "constraints" | "indexes" | "triggers" | "policies" => part,
                    _ => "overview",
                };
                let owner = node.owner();
                self.load_info(window, &owner);
                self.open_object(window, &owner, page);
                self.publish(window);
                return;
            },
            _ => {},
        }
        match parsed {
            Some(node @ Node::Object { .. }) => {
                self.selection.replace(Some(node.clone()));
                self.load_info(window, &node);
                let has_rows = matches!(&node, Node::Object { kind, .. } if kind.has_rows());
                self.open_object(window, &node, if has_rows { "data" } else { "overview" });
                self.publish(window);
            },
            Some(_) => self.toggle_node(window, id),
            None => {},
        }
    }

    pub(super) fn load_info(&self, window: &AppWindow, node: &Node) {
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
        let key = node.id();
        if matches!(
            self.info.borrow().get(&key),
            Some(Load::Ready(_) | Load::Loading)
        ) {
            return;
        }
        let Some(target) = self.target_for(*server, database) else {
            return;
        };
        self.info.borrow_mut().insert(key.clone(), Load::Loading);
        let weak = window.as_weak();
        let object = DbObject {
            schema: schema.clone(),
            name: name.clone(),
            kind: *kind,
        };
        self.backend.describe(
            target,
            object,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    let load = match result {
                        Ok(info) => Load::Ready(info),
                        Err(message) => Load::Failed(message),
                    };
                    c.info.borrow_mut().insert(key.clone(), load.clone());
                    c.tree.borrow_mut().set_details(&key, load);
                    c.publish(w);
                    c.publish_page(w);
                    // A Query result waiting for its table's key can now be judged editable.
                    if c.query_result.borrow().is_some() && !w.get_results_editable() {
                        c.result_shape_refresh(w);
                    }
                    let reopen = c
                        .design_reopen
                        .borrow()
                        .as_ref()
                        .is_some_and(|n| n.id() == key);
                    if reopen && let Some(node) = c.design_reopen.borrow_mut().take() {
                        c.design_edit(w, &node);
                    }
                    // A Data screen that waited for this key loads its first page now.
                    if c.data_awaits_key.get()
                        && c.data.borrow().as_ref().is_some_and(|d| {
                            Node::Object {
                                server: d.server,
                                database: d.database.clone(),
                                schema: d.schema.clone(),
                                name: d.name.clone(),
                                kind: d.kind,
                            }
                            .id()
                                == key
                        })
                    {
                        c.load_data(w);
                    }
                    // The Data screen's editability depends on the key this just described.
                    if c.data.borrow().is_some() {
                        c.render_data(w);
                    }
                });
            }),
        );
    }

    /// Settings › Count rows: the exact row count of every table in a Tables folder that was
    /// just opened, in one script on the database's session.
    pub(super) fn count_rows(&self, window: &AppWindow, group: &Node) {
        // Never inside the user's open transaction: a count that failed would abort it.
        if !crate::prefs::count_rows() || self.txn.get() != TxnState::Idle {
            return;
        }
        let Node::Group {
            server,
            database,
            schema,
            ..
        } = group
        else {
            return;
        };
        let tables: Vec<String> = self
            .tree
            .borrow()
            .catalog(*server, database)
            .map(|c| {
                c.objects
                    .iter()
                    .filter(|o| o.schema == *schema && o.kind == ObjectKind::Table)
                    .map(|o| o.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        if tables.is_empty() {
            return;
        }
        let Some(target) = self.target_for(*server, database) else {
            return;
        };
        let statements: Vec<String> = tables
            .iter()
            .map(|t| {
                format!(
                    "SELECT count(*) FROM {}.{}",
                    quote_ident(schema),
                    quote_ident(t)
                )
            })
            .collect();
        let ids: Vec<String> = tables
            .iter()
            .map(|t| {
                Node::Object {
                    server: *server,
                    database: database.clone(),
                    schema: schema.clone(),
                    name: t.clone(),
                    kind: ObjectKind::Table,
                }
                .id()
            })
            .collect();
        let weak = window.as_weak();
        self.backend.run(
            target,
            statements,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    let Ok(report) = result else { return };
                    for (id, statement) in ids.iter().zip(&report.statements) {
                        if let StatementOutcome::Done { result, .. } = &statement.outcome
                            && let Some(n) = result
                                .rows
                                .first()
                                .and_then(|r| r.first().cloned().flatten())
                                .and_then(|v| v.parse::<u64>().ok())
                        {
                            c.tree.borrow_mut().set_count(id, n);
                        }
                    }
                    c.publish(w);
                });
            }),
        );
    }

    /// Ask before taking a server off the list (sidebar menu and the Servers screen).
    pub(super) fn ask_remove_server(&self, window: &AppWindow, id: u32) {
        let name = self
            .store
            .borrow()
            .get(id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        self.ask(
            window,
            Pending::RemoveServer(id),
            &format!("Remove {name} from the list?"),
            &["Its connection details and saved password are forgotten. The server and its data are not touched.".to_owned()],
            "Remove",
        );
    }

    /// Read the pinned nodes saved beside the server list.
    pub fn load_pins(&self) {
        if let Some(p) = self.store_path.as_deref() {
            let pins: Vec<String> = std::fs::read_to_string(p.with_file_name("pins.json"))
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            self.tree.borrow_mut().pins = pins;
        }
    }

    /// Pin or unpin `node` at the top of the navigator, and remember it.
    pub(super) fn toggle_pin(&self, window: &AppWindow, node: &Node) {
        let id = node.id();
        {
            let mut tree = self.tree.borrow_mut();
            if let Some(at) = tree.pins.iter().position(|p| *p == id) {
                tree.pins.remove(at);
            } else {
                tree.pins.push(id);
            }
            if let Some(p) = self.store_path.as_deref()
                && let Ok(text) = serde_json::to_string_pretty(&tree.pins)
            {
                let _ = std::fs::write(p.with_file_name("pins.json"), text);
            }
        }
        self.publish(window);
    }

    /// Whether `node` is pinned.
    pub(super) fn is_pinned(&self, node: &Node) -> bool {
        self.tree.borrow().pins.contains(&node.id())
    }

    /// What dragging navigator row `id` into the editor writes: the name as SQL.
    pub(super) fn drag_name(&self, id: &str) -> String {
        // A plain lower-case name needs no quotes; anything else gets them.
        let q = |name: &str| {
            if crate::designer::valid_ident(name) && name == name.to_lowercase() {
                name.to_owned()
            } else {
                quote_ident(name)
            }
        };
        let id = id.strip_prefix(PIN_PREFIX).unwrap_or(id);
        match Node::parse(id) {
            Some(Node::Object {
                schema, name, kind, ..
            }) => {
                if kind == ObjectKind::MaterializedView || schema == "public" {
                    q(&name)
                } else {
                    format!("{}.{}", q(&schema), q(&name))
                }
            },
            Some(Node::Item { part, item, .. }) if part == "columns" => q(&item),
            Some(Node::Schema { schema, .. }) => q(&schema),
            Some(Node::Role { role, .. }) => q(&role),
            _ => String::new(),
        }
    }

    /// Text dropped on the editor at `line` and `col` (counted from 0, in characters): put
    /// there, with a space on either side where it would run into a word.
    pub(super) fn drop_into_editor(&self, window: &AppWindow, text: &str, line: usize, col: usize) {
        if text.is_empty() {
            return;
        }
        let sql = self.sql.borrow().clone();
        let mut at = sql.len();
        let mut start = 0;
        for (i, l) in sql.split('\n').enumerate() {
            if i == line {
                at = start + l.char_indices().nth(col).map_or(l.len(), |(b, _)| b);
                break;
            }
            start += l.len() + 1;
        }
        // A space where the name would touch the text around it.
        let before = match sql[..at].chars().next_back() {
            Some(c) if !c.is_whitespace() && c != '(' && c != '.' => " ",
            _ => "",
        };
        let after = match sql[at..].chars().next() {
            Some(c) if c.is_alphanumeric() || c == '_' || c == '"' => " ",
            _ => "",
        };
        let piece = format!("{before}{text}{after}");
        let next = format!("{}{piece}{}", &sql[..at], &sql[at..]);
        self.sql.replace(next.clone());
        window.set_sql_text(next.as_str().into());
        super::publish_editor(window, &next);
        self.publish_tabs(window);
        self.move_caret(window, at + piece.len(), None);
    }

    /// A short message in the corner (Settings › Restore defaults).
    pub fn notify(&self, window: &AppWindow, text: &str) {
        self.toast(window, text, false);
    }

    /// The search box changed: index the columns of every loaded database once, so the search
    /// reaches columns of tables that were never opened.
    pub(super) fn index_columns(&self, window: &AppWindow) {
        if self.tree_filter.borrow().trim().is_empty() {
            return;
        }
        let wanted = self.tree.borrow().unindexed();
        for (server, database) in wanted {
            let Some(target) = self.target_for(server, &database) else {
                continue;
            };
            // Marked at once so typing does not send the same query again.
            self.tree
                .borrow_mut()
                .set_column_index(server, &database, Vec::new());
            let weak = window.as_weak();
            let db = database.clone();
            self.backend.run(
                target,
                vec![
                    "SELECT table_schema, table_name, column_name, data_type \
                     FROM information_schema.columns ORDER BY table_schema, table_name, ordinal_position"
                        .to_owned(),
                ],
                Box::new(move |result| {
                    on_ui(&weak, move |c, w| {
                        let Ok(report) = result else { return };
                        let Some(rs) = report.last_result() else { return };
                        let cell = |r: &Vec<Option<String>>, i: usize| {
                            r.get(i).cloned().flatten().unwrap_or_default()
                        };
                        let columns = rs
                            .rows
                            .iter()
                            .map(|r| (cell(r, 0), cell(r, 1), cell(r, 2), cell(r, 3)))
                            .collect();
                        c.tree.borrow_mut().set_column_index(server, &db, columns);
                        c.publish(w);
                    });
                }),
            );
        }
    }

    /// A submenu of the navigator menu opened: show its entries.
    pub(super) fn menu_open_sub(&self, window: &AppWindow, parent: &str) {
        let items: Vec<SharedString> = self
            .menu_children
            .borrow()
            .iter()
            .filter(|(p, _)| p == parent)
            .map(|(_, l)| SharedString::from(l.as_str()))
            .collect();
        window.set_context_sub_items(ModelRc::new(VecModel::from(items)));
    }

    /// The database the editor points at, for Settings › Reopen at startup.
    pub fn last_target(&self) -> Option<(u32, String)> {
        self.target.borrow().clone()
    }

    /// Settings › Navigator: system schemas and column types.
    pub fn tree_options(&self, window: &AppWindow, show_system: bool, column_types: bool) {
        {
            let mut tree = self.tree.borrow_mut();
            tree.show_system = show_system;
            tree.column_types = column_types;
        }
        self.publish(window);
    }

    /// Open `database` on `server` as at the end of the last session: connect, unfold it in
    /// the navigator and point the editor at it.
    pub fn reopen(&self, window: &AppWindow, server: u32, database: &str) {
        if self.store.borrow().get(server).is_none() {
            return;
        }
        self.connect(window, server);
        let node = Node::Database {
            server,
            database: database.to_owned(),
        };
        if let Some(fetch) = self.tree.borrow_mut().expand(&node.id()) {
            self.dispatch(window, fetch);
        }
        self.select_node(window, &node.id());
    }

    /// Generate SQL › SELECT / INSERT / UPDATE / DELETE: the statement over the table's
    /// columns in a new editor tab, values as `:name` parameters.
    fn generate_sql(&self, window: &AppWindow, node: &Node, label: &str) {
        let Node::Object {
            server,
            database,
            schema,
            name,
            ..
        } = node
        else {
            return;
        };
        let info = match self.info.borrow().get(&node.id()) {
            Some(Load::Ready(info)) => Some(info.clone()),
            _ => None,
        };
        let Some(info) = info else {
            self.load_info(window, node);
            self.toast(
                window,
                "Reading the columns; choose it again in a moment.",
                false,
            );
            return;
        };
        let table = format!("{}.{}", quote_ident(schema), quote_ident(name));
        let key: Vec<String> = info
            .constraints
            .iter()
            .find(|c| c.kind == "PRIMARY KEY")
            .map(|c| c.columns.clone())
            .unwrap_or_default();
        let sql = match label {
            action::GEN_INSERT => crate::generate::insert(&table, &info.columns),
            action::GEN_UPDATE => crate::generate::update(&table, &info.columns, &key),
            action::GEN_DELETE => crate::generate::delete(&table, &key),
            _ => crate::generate::select(&table, &info.columns, &[]),
        };
        self.set_target(*server, database);
        self.new_tab(window, Some(&format!("{label} {name}")), &sql);
        window.set_screen("workspace".into());
        self.publish(window);
    }

    pub(super) fn refresh_tree(&self, window: &AppWindow) {
        self.catalog_requested.borrow_mut().clear();
        let fetches = self.tree.borrow_mut().refresh();
        self.info.borrow_mut().clear();
        for fetch in fetches {
            self.dispatch(window, fetch);
        }
        self.publish(window);
        self.catalog_changed(window);
    }

    pub(super) fn inspector_action(&self, window: &AppWindow, label: &str) {
        let Some(mut node) = self.selection.borrow().clone() else {
            return;
        };
        // A partition, a referencing table or a dependent view acts as that object.
        if let Some(object) = node.stands_for() {
            node = object;
        }
        let owner = node.owner();
        match label {
            action::MONITOR => {
                window.set_screen("monitor".into());
                self.monitor_follow(window);
                return;
            },
            action::SERVER_INFO => {
                self.select_node(window, &Node::Server(node.server()).id());
                window.set_inspector_visible(true);
                return;
            },
            action::RECONNECT => {
                let busy = self.txn.get() != TxnState::Idle
                    && self
                        .target
                        .borrow()
                        .as_ref()
                        .is_some_and(|(s, _)| *s == node.server());
                if busy {
                    self.toast(
                        window,
                        "Commit or roll back the open transaction first.",
                        true,
                    );
                } else {
                    self.disconnect(window, node.server());
                    self.connect(window, node.server());
                }
                return;
            },
            action::PIN | action::UNPIN => {
                self.toggle_pin(window, &node);
                return;
            },
            action::DUPLICATE_SERVER => {
                self.duplicate_server(window, node.server());
                return;
            },
            action::REMOVE_SERVER => {
                self.ask_remove_server(window, node.server());
                return;
            },
            action::ADD_COLUMN => {
                self.design_edit(window, &owner);
                return;
            },
            action::COPY_COLUMNS => {
                let names = match self.info.borrow().get(&owner.id()) {
                    Some(Load::Ready(info)) => info
                        .columns
                        .iter()
                        .map(|c| quote_ident(&c.name))
                        .collect::<Vec<_>>()
                        .join(", "),
                    _ => return,
                };
                window.invoke_copy_text(names.as_str().into());
                self.toast(window, "Copied the column names", false);
                return;
            },
            action::REFRESH
                if matches!(
                    node,
                    Node::Part { .. } | Node::Item { .. } | Node::Object { .. }
                ) =>
            {
                self.info.borrow_mut().remove(&owner.id());
                self.tree
                    .borrow_mut()
                    .set_details(&owner.id(), Load::Loading);
                self.load_info(window, &owner);
                self.publish(window);
                return;
            },
            action::QUERY_TABLE if matches!(&node, Node::Item { part, .. } if part == "columns") =>
            {
                if let Node::Item {
                    server,
                    database,
                    schema,
                    name,
                    item,
                    ..
                } = &node
                {
                    self.set_target(*server, database);
                    let sql = format!(
                        "SELECT {col}, count(*)\nFROM {}.{}\nGROUP BY {col}\nORDER BY count(*) DESC\nLIMIT 100;",
                        quote_ident(schema),
                        quote_ident(name),
                        col = quote_ident(item),
                    );
                    self.new_tab(window, Some(&format!("{name}.{item}")), &sql);
                    window.set_screen("workspace".into());
                    self.publish(window);
                }
                return;
            },
            action::COPY_NAME if matches!(node, Node::Role { .. }) => {
                if let Node::Role { role, .. } = &node {
                    window.invoke_copy_text(quote_ident(role).as_str().into());
                    self.toast(window, &format!("Copied {}", quote_ident(role)), false);
                }
                return;
            },
            // An entry's own actions act on the entry, not on its table; a role's act on the
            // role, not on its database.
            action::COPY_NAME | action::DROP | action::RENAME
                if matches!(node, Node::Item { .. } | Node::Role { .. }) =>
            {
                self.object_action(window, &node, label);
                return;
            },
            _ => {},
        }
        let node = owner;
        if maint_view::offered(&node).contains(&label) {
            self.maintenance(window, &node, label);
            return;
        }
        if self.object_action(window, &node, label) {
            return;
        }
        match label {
            action::CONNECT => self.connect(window, node.server()),
            action::DISCONNECT => self.disconnect_checked(window, node.server()),
            action::EDIT => {
                self.edit_server(window, node.server());
                window.set_server_form_open(true);
            },
            action::NEW_QUERY => {
                // A fresh tab on this database, so the tab being
                // worked in keeps its text and its database. A blank tab is reused.
                let database = node.database().map(str::to_owned).or_else(|| {
                    self.store
                        .borrow()
                        .get(node.server())
                        .map(|p| p.params.database.clone())
                });
                window.set_screen("workspace".into());
                if !self.sql.borrow().trim().is_empty() || self.tabs.borrow().is_empty() {
                    self.new_tab(window, None, "");
                }
                if let Some(database) = database {
                    self.set_target(node.server(), &database);
                }
                self.publish(window);
            },
            action::BROWSE => {
                self.open_data(window, &node);
            },
            action::EDIT_STRUCTURE => self.design_edit(window, &node),
            action::DETAILS => self.open_object(window, &node, "columns"),
            action::IMPORT => {
                self.open_object(window, &node, "data");
                self.import_start(window);
            },
            action::SHOW_DDL | action::GEN_DDL => self.open_object(window, &node, "ddl"),
            action::OPEN_DEFINITION => self.open_object(window, &node, "definition"),
            action::REFRESH_MATVIEW => {
                if let Node::Object {
                    server,
                    database,
                    schema,
                    name,
                    ..
                } = &node
                {
                    self.set_target(*server, database);
                    let statement = format!(
                        "REFRESH MATERIALIZED VIEW {}.{}",
                        quote_ident(schema),
                        quote_ident(name)
                    );
                    let Some(target) = self.target_for(*server, database) else {
                        return;
                    };
                    let weak = window.as_weak();
                    let key = node.id();
                    let label = name.clone();
                    self.toast(window, &format!("Refreshing {label}…"), false);
                    self.backend.run(
                        target,
                        vec![statement],
                        Box::new(move |result| {
                            on_ui(&weak, move |c, w| {
                                let failure = match &result {
                                    Err(m) => Some(m.clone()),
                                    Ok(r) => r.failure().map(|f| match &f.outcome {
                                        StatementOutcome::Failed { message, .. } => message.clone(),
                                        StatementOutcome::Done { .. } => String::new(),
                                    }),
                                };
                                match failure {
                                    Some(m) => c.toast(w, &format!("Refresh failed: {m}"), true),
                                    None => {
                                        c.toast(w, &format!("{label} refreshed"), false);
                                        c.info.borrow_mut().remove(&key);
                                        if let Some(node) = Node::parse(&key) {
                                            c.load_info(w, &node);
                                        }
                                    },
                                }
                            });
                        }),
                    );
                }
            },
            action::DIAGRAM => {
                if let Some(database) = node.database() {
                    self.set_target(node.server(), database);
                    window.set_screen("diagram".into());
                    self.erd_follow(window);
                    self.publish(window);
                }
            },
            action::COMPARE => {
                if let Some(database) = node.database() {
                    self.compare_from(window, node.server(), database);
                }
            },
            action::TRANSFER => {
                if let Some(database) = node.database() {
                    self.compare_from(window, node.server(), database);
                }
                self.compare_mode(window, "transfer");
            },
            action::SECURITY => {
                if let Some(database) = node.database() {
                    self.security_open_at(window, node.server(), database, None);
                }
            },
            action::TABLE_SECURITY => {
                if let Node::Object {
                    server,
                    database,
                    schema,
                    name,
                    ..
                } = &node
                {
                    self.security_open_at(
                        window,
                        *server,
                        database,
                        Some((schema.clone(), name.clone())),
                    );
                }
            },
            action::NEW_TABLE => {
                if let Some(database) = node.database() {
                    self.set_target(node.server(), database);
                }
                let schema = match &node {
                    Node::Schema { schema, .. } | Node::Group { schema, .. } => schema.clone(),
                    _ => "public".to_owned(),
                };
                self.design_new(window, &schema);
            },
            action::GEN_SELECT | action::GEN_INSERT | action::GEN_UPDATE | action::GEN_DELETE => {
                self.generate_sql(window, &node, label);
            },
            action::EXPORT_DATA => {
                if let Node::Object {
                    server,
                    database,
                    schema,
                    name,
                    ..
                } = &node
                    && let Some(target) = self.target_for(*server, database)
                {
                    let sql = format!(
                        "SELECT * FROM {}.{}",
                        quote_ident(schema),
                        quote_ident(name)
                    );
                    self.export_sql(window, target, sql, &format!("{name}.csv"));
                }
            },
            action::QUERY_TABLE => {
                if let Node::Object {
                    server,
                    database,
                    schema,
                    name,
                    kind,
                } = &node
                {
                    self.set_target(*server, database);
                    let sql = {
                        let tree = self.tree.borrow();
                        starter_for(*kind, schema, name, tree.info(&node.id()))
                    };
                    self.new_tab(window, Some(name), &sql);
                    window.set_screen("workspace".into());
                    self.publish(window);
                }
            },
            _ => {},
        }
    }
}
