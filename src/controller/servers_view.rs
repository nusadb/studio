//! Saved servers: the list, the connection form, connecting and the connection test.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Controller {
    // ── Servers ─────────────────────────────────────────────────────────────

    /// One display-ready row for a saved server.
    fn server_row(&self, profile: &ServerProfile) -> ServerRow {
        let now = unix_now();
        let tree = self.tree.borrow();
        let databases = tree.databases(profile.id);
        let p = &profile.params;
        let password = if profile.remember {
            "keychain"
        } else if !p.password.is_empty() {
            "session"
        } else {
            "none"
        };
        let live = matches!(profile.status, ConnectionStatus::Connected);
        ServerRow {
            id: id_for_ui(profile.id),
            name: profile.name.as_str().into(),
            endpoint: p.endpoint().into(),
            detail: p.detail().into(),
            env: profile.environment.as_tag().into(),
            status: profile.status.as_tag().into(),
            tls: p.tls,
            last_used: profile
                .last_used
                .map_or_else(
                    || "Never connected".to_owned(),
                    |when| format!("Last connected {}", ago(now, when)),
                )
                .into(),
            last_ago: profile
                .last_used
                .map_or_else(|| "Never".to_owned(), |when| ago(now, when))
                .into(),
            // A date only once "ago" is vague; the clock time would be in UTC, not local time.
            last_at: profile
                .last_used
                .filter(|when| (86_400..604_800).contains(&now.saturating_sub(*when)))
                .map(super::civil_date)
                .unwrap_or_default()
                .into(),
            folder: profile.folder.as_str().into(),
            group_start: false,
            group_label: SharedString::new(),
            user: p.user.as_str().into(),
            database: p.database.as_str().into(),
            host: p.host.as_str().into(),
            port: p.port.to_string().into(),
            ssh: p
                .ssh
                .as_ref()
                .map(|t| format!("{}@{}:{}", t.user, t.host, t.port))
                .unwrap_or_default()
                .into(),
            ssh_auth: p
                .ssh
                .as_ref()
                .map(|t| {
                    if !t.key_path.is_empty() {
                        format!("key {}", t.key_path)
                    } else if !t.password.is_empty() {
                        "password (this session)".to_owned()
                    } else {
                        "SSH agent or default key".to_owned()
                    }
                })
                .unwrap_or_default()
                .into(),
            ca_path: p.ca_path.as_str().into(),
            password: password.into(),
            version: if live {
                self.versions
                    .borrow()
                    .get(&profile.id)
                    .cloned()
                    .unwrap_or_default()
                    .into()
            } else {
                SharedString::new()
            },
            databases: match (live, databases) {
                (true, Some(list)) => i32::try_from(list.len()).unwrap_or(0),
                _ => -1,
            },
            database_list: databases
                .filter(|_| live)
                .map(|list| list.join(", "))
                .unwrap_or_default()
                .into(),
            error: if matches!(profile.status, ConnectionStatus::Error) {
                tree.databases_error(profile.id).unwrap_or_default().into()
            } else {
                SharedString::new()
            },
            metrics: profile.metrics.as_str().into(),
            read_only: p.read_only,
            init_sql: p.init_sql.as_str().into(),
        }
    }

    /// The Servers screen's rows: filtered, grouped by folder (named folders first, A to Z),
    /// in saved order within a group.
    pub(super) fn server_rows(&self, store: &ServerStore) -> Vec<ServerRow> {
        let (text, env) = self.server_filter.borrow().clone();
        let text = text.trim().to_lowercase();
        let mut shown: Vec<&ServerProfile> = store
            .all()
            .filter(|p| env.is_empty() || p.environment.as_tag() == env)
            .filter(|p| {
                text.is_empty()
                    || [
                        p.name.as_str(),
                        p.params.host.as_str(),
                        p.params.user.as_str(),
                        p.params.database.as_str(),
                        p.folder.as_str(),
                    ]
                    .iter()
                    .any(|f| f.to_lowercase().contains(&text))
            })
            .collect();
        let grouped = store.all().any(|p| !p.folder.trim().is_empty());
        if grouped {
            shown.sort_by_key(|p| {
                let f = p.folder.trim().to_lowercase();
                (f.is_empty(), f)
            });
        }
        let mut last: Option<String> = None;
        shown
            .into_iter()
            .map(|p| {
                let mut row = self.server_row(p);
                let folder = p.folder.trim().to_owned();
                if grouped && last.as_deref() != Some(folder.as_str()) {
                    row.group_start = true;
                    row.group_label = if folder.is_empty() {
                        "No folder".into()
                    } else {
                        folder.as_str().into()
                    };
                    last = Some(folder);
                }
                row
            })
            .collect()
    }

    /// The details panel: the focused server, if it still exists.
    pub(super) fn publish_server_focus(&self, window: &AppWindow, store: &ServerStore) {
        let focus = self.server_focus.get().and_then(|id| store.get(id));
        match focus {
            Some(p) => {
                window.set_server_focus(self.server_row(p));
                window.set_server_focus_id(id_for_ui(p.id));
            },
            None => window.set_server_focus_id(NO_SELECTION),
        }
        let total = store.all().count();
        window.set_server_total(i32::try_from(total).unwrap_or(0));
        let live = store
            .all()
            .filter(|p| matches!(p.status, ConnectionStatus::Connected))
            .count();
        window.set_server_summary(
            format!(
                "{total} saved server{} · {live} connected",
                if total == 1 { "" } else { "s" }
            )
            .into(),
        );
    }

    pub(super) fn server_filter(&self, window: &AppWindow, text: &str, env: &str) {
        self.server_filter
            .replace((text.to_owned(), env.to_owned()));
        self.publish(window);
    }

    pub(super) fn focus_server(&self, window: &AppWindow, id: i32) {
        self.server_focus.set(u32::try_from(id).ok());
        // Only the details panel changes: rebuilding the list would swallow the click on a
        // row's button that picked the row.
        let store = self.store.borrow();
        self.publish_server_focus(window, &store);
    }

    /// "New query": a fresh editor tab on the server's login database, connecting first.
    pub(super) fn server_new_query(&self, window: &AppWindow, id: u32) {
        let Some((database, live)) = self.store.borrow().get(id).map(|p| {
            (
                p.params.database.clone(),
                matches!(p.status, ConnectionStatus::Connected),
            )
        }) else {
            return;
        };
        if !live {
            self.connect(window, id);
        }
        self.set_target(id, &database);
        self.new_tab(window, None, "");
        window.set_screen("workspace".into());
        self.publish(window);
    }

    /// "Browse…" beside a file field of the form.
    pub(super) fn pick_form_file(&self, window: &AppWindow, which: &str) {
        let dialog = rfd::FileDialog::new();
        let dialog = if which == "ca" {
            dialog
                .set_title("CA certificate bundle")
                .add_filter("Certificates", &["pem", "crt", "cer"])
                .add_filter("All files", &["*"])
        } else {
            let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
            let dialog = dialog.set_title("SSH private key");
            match home {
                Some(h) => dialog.set_directory(std::path::Path::new(&h).join(".ssh")),
                None => dialog,
            }
        };
        let Some(path) = dialog.pick_file() else {
            return;
        };
        let path: SharedString = path.display().to_string().into();
        if which == "ca" {
            window.set_draft_ca_path(path);
        } else {
            window.set_draft_ssh_key(path);
        }
        window.invoke_draft_changed();
    }

    /// Write the server list to disk, reporting a failure in the form.
    pub(super) fn persist(&self, window: &AppWindow) {
        let Some(path) = &self.store_path else {
            return;
        };
        if let Err(error) = self.store.borrow().save(path) {
            window.set_form_error(
                format!(
                    "Saved for this session, but the list could not be written to {}: {error}",
                    path.display()
                )
                .into(),
            );
        }
    }

    /// Load the server `id` into the connection form.
    pub(super) fn edit_server(&self, window: &AppWindow, id: u32) {
        let draft = self.store.borrow().get(id).map(ServerDraft::from_profile);
        let Some(draft) = draft else {
            return;
        };
        self.form_server.set(Some(id));
        write_draft(window, &draft);
        clear_feedback(window);
        self.publish(window);
    }

    /// Return the form to an empty "new server" state.
    pub(super) fn reset_form(&self, window: &AppWindow) {
        self.form_server.set(None);
        write_draft(window, &ServerDraft::default());
        clear_feedback(window);
        self.publish(window);
    }

    /// Validate the form and either update the server being edited or add a new one.
    pub(super) fn save(&self, window: &AppWindow) {
        let valid = match read_draft(window).validate() {
            Ok(valid) => valid,
            Err(error) => {
                window.set_form_error(error.to_string().into());
                return;
            },
        };
        window.set_form_error(SharedString::new());

        let existing = self
            .form_server
            .get()
            .filter(|id| self.store.borrow().get(*id).is_some());
        let before = existing.and_then(|id| self.store.borrow().get(id).cloned());

        let id = match existing {
            Some(id) => {
                let changed = self
                    .store
                    .borrow()
                    .get(id)
                    .is_some_and(|p| p.params != valid.params);
                self.store.borrow_mut().update(id, valid);
                // Sessions were opened with the old address or credentials; they no longer
                // describe this server.
                if changed {
                    self.drop_sessions(id);
                }
                id
            },
            None => self.store.borrow_mut().insert(valid),
        };

        self.form_server.set(Some(id));
        self.server_focus.set(Some(id));
        // Saved: the form has done its job.
        window.set_server_form_open(false);
        self.vault_saved(window, before, id);
        self.persist(window);
        self.publish(window);
    }

    /// Open the form on a copy of server `id`, as a new server named "… copy".
    pub(super) fn duplicate_server(&self, window: &AppWindow, id: u32) {
        let Some(profile) = self.store.borrow().get(id).cloned() else {
            return;
        };
        let mut draft = ServerDraft::from_profile(&profile);
        draft.name = format!("{} copy", profile.name);
        // A copy is a new connection: its passwords are asked for again, not carried over.
        draft.password.clear();
        draft.ssh_password.clear();
        draft.remember = false;
        self.reset_form(window);
        write_draft(window, &draft);
        window.set_server_form_open(true);
    }

    /// Save the server list to a JSON file, without passwords.
    pub(super) fn export_servers(&self, window: &AppWindow) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Export servers")
            .set_file_name("nusadb-servers.json")
            .add_filter("JSON", &["json"])
            .save_file()
        else {
            return;
        };
        let written = self
            .store
            .borrow()
            .export_json()
            .map_err(|e| e.to_string())
            .and_then(|text| std::fs::write(&path, text).map_err(|e| e.to_string()));
        match written {
            Ok(()) => self.toast(
                window,
                &format!("Saved the server list to {} (no passwords)", path.display()),
                false,
            ),
            Err(e) => self.toast(window, &format!("Could not save: {e}"), true),
        }
    }

    /// Add servers from a list saved with Export.
    pub(super) fn import_servers(&self, window: &AppWindow) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Import servers")
            .add_filter("JSON", &["json"])
            .pick_file()
        else {
            return;
        };
        let added = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| {
                self.store
                    .borrow_mut()
                    .import_json(&text)
                    .map_err(|_| "This is not a server list exported by Studio.".to_owned())
            });
        match added {
            Ok(0) => self.toast(window, "Every server in that list is already here.", false),
            Ok(n) => {
                self.persist(window);
                self.publish(window);
                self.toast(
                    window,
                    &format!("Added {n} server(s). Passwords are asked when connecting."),
                    false,
                );
            },
            Err(e) => self.toast(window, &e, true),
        }
    }

    /// Remove the server `id` and everything that pointed at it.
    pub(super) fn remove(&self, window: &AppWindow, id: u32) {
        if self.server_focus.get() == Some(id) {
            self.server_focus.set(None);
        }
        self.drop_sessions(id);
        let removed = self.store.borrow().get(id).cloned();
        if !self.store.borrow_mut().remove(id) {
            return;
        }
        if let Some(profile) = removed {
            self.vault_removed(&profile);
        }
        if self
            .selection
            .borrow()
            .as_ref()
            .is_some_and(|n| n.server() == id)
        {
            self.selection.replace(None);
        }
        self.persist(window);
        if self.form_server.get() == Some(id) {
            self.reset_form(window);
        } else {
            self.publish(window);
        }
        self.publish_data(window);
    }

    /// Close the sessions of `id` and forget what was loaded from it.
    pub(super) fn drop_sessions(&self, id: u32) {
        self.backend.disconnect(id);
        self.tree.borrow_mut().forget_server(id);
        self.info
            .borrow_mut()
            .retain(|key, _| Node::parse(key).is_none_or(|n| n.server() != id));
        self.store
            .borrow_mut()
            .set_status(id, ConnectionStatus::Disconnected);
        if self.target.borrow().as_ref().is_some_and(|(s, _)| *s == id) {
            self.target.replace(None);
            self.txn.set(TxnState::Idle);
        }
        if self.data.borrow().as_ref().is_some_and(|d| d.server == id) {
            self.data.replace(None);
        }
    }

    /// Open the server: load its databases, which proves the session works.
    pub(super) fn connect(&self, window: &AppWindow, id: u32) {
        let fetch = self.tree.borrow_mut().expand(&server_node_id(id));
        match fetch {
            Some(fetch) => self.dispatch(window, fetch),
            // Already loaded (or loading): reconnecting means reloading.
            None => {
                self.tree.borrow_mut().forget_server(id);
                if let Some(fetch) = self.tree.borrow_mut().expand(&server_node_id(id)) {
                    self.dispatch(window, fetch);
                }
            },
        }
        self.publish(window);
    }

    pub(super) fn disconnect(&self, window: &AppWindow, id: u32) {
        self.drop_sessions(id);
        self.publish(window);
        self.publish_data(window);
    }

    /// A target on `server` for `database`.
    pub(super) fn target_for(&self, server: u32, database: &str) -> Option<Target> {
        let store = self.store.borrow();
        let profile = store.get(server)?;
        Some(Target {
            server,
            params: profile.params.clone(),
            database: database.to_owned(),
        })
    }

    /// Start a fetch the tree asked for.
    pub(super) fn dispatch(&self, window: &AppWindow, fetch: Fetch) {
        let weak = window.as_weak();
        match fetch {
            Fetch::Databases(server) => {
                let login = self
                    .store
                    .borrow()
                    .get(server)
                    .map(|p| p.params.database.clone());
                let Some(target) = login.and_then(|db| self.target_for(server, &db)) else {
                    return;
                };
                self.store
                    .borrow_mut()
                    .set_status(server, ConnectionStatus::Connecting);
                self.backend.server_info(
                    target,
                    Box::new(move |result| {
                        on_ui(&weak, move |c, w| c.databases_loaded(w, server, result));
                    }),
                );
            },
            Fetch::Catalog { server, database } => {
                let Some(target) = self.target_for(server, &database) else {
                    return;
                };
                self.backend.catalog(
                    target,
                    Box::new(move |result| {
                        on_ui(&weak, move |c, w| {
                            c.tree.borrow_mut().set_catalog(server, &database, result);
                            c.publish(w);
                            // An open palette lists this database's objects now too.
                            let palette = w.global::<crate::ui::PaletteStore>();
                            if palette.get_open() {
                                c.palette_search(w, palette.get_query().as_str());
                            }
                        });
                    }),
                );
            },
            Fetch::Describe(node) => {
                // Already described (it was selected before): hand the tree what is known.
                let known = self.info.borrow().get(&node.id()).cloned();
                match known {
                    Some(load @ (Load::Ready(_) | Load::Failed(_))) => {
                        self.tree.borrow_mut().set_details(&node.id(), load);
                    },
                    _ => self.load_info(window, &node),
                }
            },
            Fetch::Counts(node) => self.count_rows(window, &node),
            Fetch::Roles { server, database } => {
                let Some(target) = self.target_for(server, &database) else {
                    return;
                };
                self.backend.security(
                    target,
                    Box::new(move |result| {
                        on_ui(&weak, move |c, w| {
                            let load = match result {
                                Ok(sec) => Load::Ready(
                                    sec.roles
                                        .iter()
                                        .map(|r| {
                                            let note = if r.superuser {
                                                "superuser"
                                            } else if r.login {
                                                "login"
                                            } else {
                                                "group"
                                            };
                                            (r.name.clone(), note.to_owned())
                                        })
                                        .collect(),
                                ),
                                Err(message) => Load::Failed(message),
                            };
                            c.tree.borrow_mut().set_roles(server, &database, load);
                            c.publish(w);
                        });
                    }),
                );
            },
        }
    }

    pub(super) fn databases_loaded(
        &self,
        window: &AppWindow,
        server: u32,
        result: Result<ServerInfo, String>,
    ) {
        let result = result.map(|info| {
            // What the navigator's System Info folder lists.
            if let Some(p) = self.store.borrow().get(server) {
                let facts = vec![
                    ("Version".to_owned(), info.version.clone()),
                    ("Endpoint".to_owned(), p.params.endpoint()),
                    (
                        "Role".to_owned(),
                        match info.superuser {
                            Some(true) => format!("{} (superuser)", info.user),
                            Some(false) => format!("{} (not a superuser)", info.user),
                            None => info.user.clone(),
                        },
                    ),
                    ("Login database".to_owned(), p.params.database.clone()),
                    (
                        "TLS".to_owned(),
                        if p.params.tls { "on" } else { "off" }.to_owned(),
                    ),
                    (
                        "Environment".to_owned(),
                        super::env_label(p.environment).to_owned(),
                    ),
                    ("Databases".to_owned(), info.databases.len().to_string()),
                ];
                self.tree.borrow_mut().set_server_info(server, facts);
            }
            self.versions.borrow_mut().insert(server, info.version);
            match info.superuser {
                Some(flag) => {
                    self.superusers.borrow_mut().insert(server, flag);
                },
                None => {
                    self.superusers.borrow_mut().remove(&server);
                },
            }
            info.databases
        });
        if result.is_ok() {
            self.store.borrow_mut().touch(server, unix_now());
            self.persist(window);
        }
        let status = if result.is_ok() {
            ConnectionStatus::Connected
        } else {
            ConnectionStatus::Error
        };
        if !self.store.borrow_mut().set_status(server, status) {
            return; // removed while loading
        }
        // The first server to come up becomes the query target, on its login database.
        if let Ok(databases) = &result
            && self.target.borrow().is_none()
        {
            let login = self
                .store
                .borrow()
                .get(server)
                .map(|p| p.params.database.clone())
                .unwrap_or_default();
            let database = if databases.contains(&login) {
                login
            } else {
                databases.first().cloned().unwrap_or(login)
            };
            self.target.replace(Some((server, database)));
        }
        self.tree.borrow_mut().set_databases(server, result);
        self.publish(window);
    }

    // ── Connection test ─────────────────────────────────────────────────────

    /// Validate the form and ask the probe whether the server is reachable.
    pub(super) fn test(&self, window: &AppWindow) {
        let valid = match read_draft(window).validate() {
            Ok(valid) => valid,
            Err(error) => {
                window.set_form_error(error.to_string().into());
                clear_result(window);
                return;
            },
        };

        window.set_form_error(SharedString::new());
        window.set_test_state("testing".into());
        window.set_test_message(format!("Contacting {}…", valid.params.endpoint()).into());

        // A test is about the form's values, which may not be saved yet, so it reports in the
        // form only and leaves the saved server's status alone.
        let weak = window.as_weak();
        self.probe.probe(
            &valid.params,
            Box::new(move |outcome| {
                let (state, message) = render_outcome(&outcome);
                let _ = weak.upgrade_in_event_loop(move |window| {
                    window.invoke_probe_finished(state.into(), message.as_str().into());
                });
            }),
        );
    }
}
