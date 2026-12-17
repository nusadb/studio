//! The command palette (Ctrl+K, or the search box in the top bar): every screen, action,
//! setting category, server, database, and every table, view, sequence and function of the
//! connected servers by name. A database the navigator has not opened has its catalog loaded
//! in the background when the palette is used, and the list grows as each one arrives.

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::ui::PaletteItem;

/// What a palette entry does.
#[derive(Debug, Clone)]
pub(super) enum Command {
    Screen(&'static str),
    Compare(&'static str),
    RunScript,
    Settings(&'static str),
    NewTab,
    RunAll,
    Format,
    Theme(bool),
    Connect(u32),
    Database(u32, String),
    Object(Node),
    OpenFavourite(String),
    DeleteFavourite(String),
}

/// One entry: what it says, a short hint, its icon, and what it does.
pub(super) struct Entry {
    label: String,
    hint: String,
    icon: &'static str,
    command: Command,
}

/// Whether every word of `query` is in `text`, in any case.
fn hit(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    query
        .split_whitespace()
        .all(|w| text.contains(&w.to_lowercase()))
}

impl Controller {
    fn palette_entries(&self) -> Vec<Entry> {
        let e = |label: &str, hint: &str, icon: &'static str, command: Command| Entry {
            label: label.to_owned(),
            hint: hint.to_owned(),
            icon,
            command,
        };
        let mut out = vec![
            e("New query tab", "Ctrl+T", "plus", Command::NewTab),
            e("Run all statements", "F5", "play", Command::RunAll),
            e("Format SQL", "Ctrl+Shift+F", "code", Command::Format),
            e(
                "Go to Query",
                "screen",
                "code",
                Command::Screen("workspace"),
            ),
            e("Go to Data", "screen", "table", Command::Screen("datagrid")),
            e(
                "Go to Design",
                "screen",
                "columns",
                Command::Screen("designer"),
            ),
            e(
                "Go to Diagram",
                "screen",
                "network",
                Command::Screen("diagram"),
            ),
            e(
                "Run SQL file…",
                "dump, migration",
                "play",
                Command::RunScript,
            ),
            e(
                "Compare schemas",
                "screen",
                "branch",
                Command::Compare("schema"),
            ),
            e(
                "Compare table data",
                "screen",
                "branch",
                Command::Compare("data"),
            ),
            e(
                "Go to Monitor",
                "screen",
                "chart",
                Command::Screen("monitor"),
            ),
            e(
                "Go to Security",
                "screen",
                "shield",
                Command::Screen("security"),
            ),
            e(
                "Go to Servers",
                "screen",
                "server",
                Command::Screen("connections"),
            ),
            e("Dark theme", "appearance", "moon", Command::Theme(true)),
            e("Light theme", "appearance", "sun", Command::Theme(false)),
        ];
        for (id, title) in [
            ("general", "General"),
            ("appearance", "Appearance"),
            ("editor", "SQL editor"),
            ("navigator", "Navigator"),
            ("data", "Data grid"),
            ("query", "Query execution"),
            ("export", "Export"),
            ("keys", "Keyboard shortcuts"),
            ("about", "About"),
        ] {
            out.push(e(
                &format!("Settings: {title}"),
                "settings",
                "settings",
                Command::Settings(id),
            ));
        }
        for f in self.favourites() {
            let first = f.sql.lines().next().unwrap_or_default().to_owned();
            out.push(e(
                &f.name,
                &format!("favourite · {first}"),
                "star",
                Command::OpenFavourite(f.name.clone()),
            ));
            out.push(e(
                &format!("Delete favourite {}", f.name),
                "favourites",
                "trash",
                Command::DeleteFavourite(f.name.clone()),
            ));
        }
        let store = self.store.borrow();
        let tree = self.tree.borrow();
        for p in store.all() {
            out.push(e(
                &format!("Connect to {}", p.name),
                &p.params.endpoint(),
                "plug",
                Command::Connect(p.id),
            ));
            for db in tree.databases(p.id).unwrap_or_default() {
                out.push(e(
                    &format!("Use database {db}"),
                    &p.name,
                    "database",
                    Command::Database(p.id, db.clone()),
                ));
                if let Some(catalog) = tree.catalog(p.id, db) {
                    for o in &catalog.objects {
                        out.push(e(
                            &format!("{}.{}", o.schema, o.name),
                            &format!("{} in {db}", o.kind.noun().to_lowercase()),
                            crate::tree::kind_tag(o.kind),
                            Command::Object(Node::Object {
                                server: p.id,
                                database: db.clone(),
                                schema: o.schema.clone(),
                                name: o.name.clone(),
                                kind: o.kind,
                            }),
                        ));
                    }
                }
            }
        }
        out
    }

    /// Fill the palette for `query`: at most 60 entries, the actions first.
    pub(super) fn palette_search(&self, window: &AppWindow, query: &str) {
        self.palette_load_catalogs(window);
        let found: Vec<Entry> = self
            .palette_entries()
            .into_iter()
            .filter(|e| hit(&format!("{} {}", e.label, e.hint), query))
            .take(60)
            .collect();
        let items: Vec<PaletteItem> = found
            .iter()
            .map(|e| PaletteItem {
                label: e.label.as_str().into(),
                hint: e.hint.as_str().into(),
                icon: e.icon.into(),
            })
            .collect();
        self.palette
            .replace(found.into_iter().map(|e| e.command).collect());
        window.set_palette_items(ModelRc::new(VecModel::from(items)));
    }

    /// Ask for the catalog of every database of a connected server that has none yet.
    fn palette_load_catalogs(&self, window: &AppWindow) {
        let wanted: Vec<Fetch> = {
            let store = self.store.borrow();
            let mut tree = self.tree.borrow_mut();
            let mut out = Vec::new();
            for p in store.all() {
                let databases = tree
                    .databases(p.id)
                    .map(<[String]>::to_vec)
                    .unwrap_or_default();
                for db in databases {
                    out.extend(tree.want_catalog(p.id, &db));
                }
            }
            out
        };
        for fetch in wanted {
            self.dispatch(window, fetch);
        }
    }

    /// Run entry `index` of the last search.
    pub(super) fn palette_run(&self, window: &AppWindow, index: usize) {
        let Some(command) = self.palette.borrow().get(index).cloned() else {
            return;
        };
        match command {
            Command::Screen(screen) => {
                window.set_screen(screen.into());
                window.invoke_screen_picked(screen.into());
            },
            Command::RunScript => self.script_pick(window, None),
            Command::Compare(mode) => {
                window.set_screen("compare".into());
                window.invoke_screen_picked("compare".into());
                self.compare_mode(window, mode);
            },
            Command::Settings(section) => {
                window.set_settings_section(section.into());
                window.set_screen("settings".into());
            },
            Command::NewTab => {
                window.set_screen("workspace".into());
                self.new_tab(window, None, "");
            },
            Command::RunAll => {
                window.set_screen("workspace".into());
                self.run_script(window);
            },
            Command::Format => {
                window.set_screen("workspace".into());
                self.format_script(window);
            },
            Command::Theme(dark) => {
                let prefs = window.global::<crate::ui::Prefs>();
                prefs.set_theme(if dark { "dark" } else { "light" }.into());
                window.global::<crate::ui::Theme>().set_dark(dark);
                window.invoke_settings_changed();
            },
            Command::Connect(server) => self.connect(window, server),
            Command::Database(server, database) => {
                let node = Node::Database { server, database };
                if let Some(fetch) = self.tree.borrow_mut().expand(&node.id()) {
                    self.dispatch(window, fetch);
                }
                self.select_node(window, &node.id());
                window.set_screen("workspace".into());
            },
            Command::Object(node) => {
                // Show where it lives: open the rows above it and pick it in the navigator.
                let fetches = self.tree.borrow_mut().reveal(&node);
                for fetch in fetches {
                    self.dispatch(window, fetch);
                }
                self.select_node(window, &node.id());
                self.open_node(window, &node.id());
            },
            Command::OpenFavourite(name) => {
                if let Some(f) = self.favourites().into_iter().find(|f| f.name == name) {
                    window.set_screen("workspace".into());
                    self.new_tab(window, Some(&f.name), &f.sql);
                }
            },
            Command::DeleteFavourite(name) => {
                let mut all = self.favourites();
                all.retain(|f| f.name != name);
                self.favourites_write(window, &all);
                self.toast(window, &format!("Deleted the favourite {name}"), false);
            },
        }
    }

    /// The saved favourites.
    pub(super) fn favourites(&self) -> Vec<crate::session::Favourite> {
        self.favourites_file()
            .map(|p| crate::session::load_favourites(&p))
            .unwrap_or_default()
    }

    fn favourites_file(&self) -> Option<std::path::PathBuf> {
        self.store_path
            .as_deref()
            .map(crate::session::favourites_path)
    }

    fn favourites_write(&self, window: &AppWindow, all: &[crate::session::Favourite]) {
        if let Some(p) = self.favourites_file()
            && let Err(e) = crate::session::save_favourites(&p, all)
        {
            self.toast(window, &format!("Could not save favourites: {e}"), true);
        }
    }

    /// Keep `sql` as favourite `name`, replacing one of the same name.
    pub(super) fn favourite_add(&self, window: &AppWindow, name: &str, sql: &str) {
        let mut all = self.favourites();
        all.retain(|f| f.name != name);
        all.push(crate::session::Favourite {
            name: name.to_owned(),
            sql: sql.to_owned(),
        });
        all.sort_by_key(|f| f.name.to_lowercase());
        self.favourites_write(window, &all);
        self.toast(window, &format!("Saved {name} to favourites"), false);
    }
}
