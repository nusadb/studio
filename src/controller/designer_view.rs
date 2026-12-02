//! The table designer: a new table or an existing one, its columns and indexes, and applying
//! the change.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Controller {
    // ── Designer ────────────────────────────────────────────────────────────

    pub(super) fn design_new(&self, window: &AppWindow, schema: &str) {
        let Some((server, database)) = self.target.borrow().clone() else {
            window.set_screen("designer".into());
            return;
        };
        let spec = designer::TableSpec {
            schema: schema.to_owned(),
            name: String::new(),
            columns: vec![designer::ColumnSpec {
                name: "id".to_owned(),
                data_type: "serial".to_owned(),
                nullable: false,
                default: String::new(),
                primary: true,
                original: None,
            }],
            primary_key_name: None,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        self.design.replace(Some(DesignState {
            server,
            database,
            original: None,
            spec,
        }));
        window.set_design_selected(-1);
        window.set_screen("designer".into());
        self.publish_design(window, true);
    }

    /// Open an existing table, from its described shape.
    pub(super) fn design_edit(&self, window: &AppWindow, node: &Node) {
        let Node::Object {
            server,
            database,
            schema,
            name,
            kind: ObjectKind::Table,
        } = node
        else {
            return;
        };
        let info = match self.info.borrow().get(&node.id()) {
            Some(Load::Ready(info)) => Some(info.clone()),
            _ => None,
        };
        let Some(info) = info else {
            // Not described yet: describe it, then come back here.
            self.design_reopen.replace(Some(node.clone()));
            self.load_info(window, node);
            window.set_screen("designer".into());
            return;
        };
        let pk = info.constraints.iter().find(|c| c.kind == "PRIMARY KEY");
        let spec = designer::TableSpec {
            schema: schema.clone(),
            name: name.clone(),
            columns: info
                .columns
                .iter()
                .map(|c| designer::ColumnSpec {
                    name: c.name.clone(),
                    data_type: c.type_spec.clone(),
                    nullable: c.nullable,
                    default: c.default.clone().unwrap_or_default(),
                    primary: pk.is_some_and(|k| k.columns.contains(&c.name)),
                    original: Some(c.name.clone()),
                })
                .collect(),
            primary_key_name: pk.map(|k| k.name.clone()),
            // Indexes a constraint creates (the key, UNIQUE, a foreign key's) change with
            // that constraint, so only the ones made on purpose are editable here.
            indexes: info
                .indexes
                .iter()
                .filter(|i| !index_backs_constraint(&i.name, &info))
                .map(|i| designer::IndexSpec {
                    name: i.name.clone(),
                    columns: i.columns.join(", "),
                    unique: i.unique,
                    predicate: String::new(),
                    original: Some(i.name.clone()),
                })
                .collect(),
            foreign_keys: info
                .constraints
                .iter()
                .filter(|c| c.kind == "FOREIGN KEY")
                .filter_map(|c| {
                    let (table, cols) = c.references.clone()?;
                    Some(designer::ForeignKeySpec {
                        name: c.name.clone(),
                        columns: c.columns.join(", "),
                        ref_table: table,
                        ref_columns: cols.join(", "),
                        on_delete: c.on_delete.clone().unwrap_or_else(|| "NO ACTION".into()),
                        on_update: c.on_update.clone().unwrap_or_else(|| "NO ACTION".into()),
                        original: Some(c.name.clone()),
                    })
                })
                .collect(),
        };
        self.set_target(*server, database);
        self.design.replace(Some(DesignState {
            server: *server,
            database: database.clone(),
            original: Some(spec.clone()),
            spec,
        }));
        window.set_design_selected(-1);
        window.set_screen("designer".into());
        self.publish_design(window, true);
    }

    /// The SQL the designer would run, or what is wrong with the form.
    pub(super) fn design_sql(state: &DesignState) -> Result<Vec<String>, String> {
        match &state.original {
            None => designer::create_all(&state.spec),
            Some(before) => designer::alter_sql(before, &state.spec),
        }
    }

    /// Push the designer's state into the window. `rebuild` replaces the column rows (after
    /// adding, removing or retyping); otherwise rows are updated in place so a field being
    /// typed into keeps its focus and caret.
    pub(super) fn publish_design(&self, window: &AppWindow, rebuild: bool) {
        let design = self.design.borrow();
        let Some(state) = design.as_ref() else {
            window.set_design_mode(SharedString::new());
            return;
        };
        let server = self
            .store
            .borrow()
            .get(state.server)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        window.set_design_mode(
            if state.original.is_some() {
                "edit"
            } else {
                "new"
            }
            .into(),
        );
        window.set_design_original(
            state
                .original
                .as_ref()
                .map(|o| format!("{}.{}", o.schema, o.name))
                .unwrap_or_default()
                .into(),
        );
        window.set_design_target(format!("{server} / {}", state.database).into());
        window.set_design_schema(state.spec.schema.as_str().into());
        window.set_design_name(state.spec.name.as_str().into());
        let rows: Vec<DesignColumn> = state
            .spec
            .columns
            .iter()
            .map(|c| {
                let before = state.original.as_ref().and_then(|o| {
                    c.original
                        .as_ref()
                        .and_then(|name| o.columns.iter().find(|x| x.name == *name))
                });
                let column_state = match before {
                    None => "new",
                    Some(b) if b != c => "changed",
                    Some(_) => "",
                };
                DesignColumn {
                    name: c.name.as_str().into(),
                    r#type: c.data_type.as_str().into(),
                    nullable: c.nullable,
                    default: c.default.as_str().into(),
                    primary: c.primary,
                    state: column_state.into(),
                }
            })
            .collect();
        let index_rows: Vec<DesignIndex> = state
            .spec
            .indexes
            .iter()
            .map(|i| {
                let before = state.original.as_ref().and_then(|o| {
                    i.original
                        .as_ref()
                        .and_then(|name| o.indexes.iter().find(|x| x.name == *name))
                });
                DesignIndex {
                    name: i.name.as_str().into(),
                    columns: i.columns.as_str().into(),
                    unique: i.unique,
                    predicate: i.predicate.as_str().into(),
                    state: match before {
                        None => "new",
                        Some(b) if b != i => "changed",
                        Some(_) => "",
                    }
                    .into(),
                }
            })
            .collect();
        let fk_rows: Vec<DesignFk> = state
            .spec
            .foreign_keys
            .iter()
            .map(|f| {
                let before = state.original.as_ref().and_then(|o| {
                    f.original
                        .as_ref()
                        .and_then(|name| o.foreign_keys.iter().find(|x| x.name == *name))
                });
                DesignFk {
                    name: f.name.as_str().into(),
                    columns: f.columns.as_str().into(),
                    ref_table: f.ref_table.as_str().into(),
                    ref_columns: f.ref_columns.as_str().into(),
                    on_delete: f.on_delete.as_str().into(),
                    on_update: f.on_update.as_str().into(),
                    state: match before {
                        None => "new",
                        Some(b) if b != f => "changed",
                        Some(_) => "",
                    }
                    .into(),
                }
            })
            .collect();
        if rebuild {
            self.design_model.set_vec(rows);
            self.design_index_model.set_vec(index_rows);
            self.design_fk_model.set_vec(fk_rows);
        } else {
            sync_model(&self.design_model, rows);
            sync_model(&self.design_index_model, index_rows);
            sync_model(&self.design_fk_model, fk_rows);
        }
        match Self::design_sql(state) {
            Ok(statements) => {
                let ddl = statements
                    .iter()
                    .map(|s| format!("{s};"))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                window.set_design_has_changes(!statements.is_empty());
                window.set_design_ddl(ddl.into());
                window.set_design_problem(SharedString::new());
            },
            Err(problem) => {
                window.set_design_has_changes(true);
                window.set_design_problem(problem.into());
            },
        }
    }

    pub(super) fn design_change(
        &self,
        window: &AppWindow,
        rebuild: bool,
        change: impl FnOnce(&mut designer::TableSpec),
    ) {
        if let Some(state) = self.design.borrow_mut().as_mut() {
            change(&mut state.spec);
        }
        self.publish_design(window, rebuild);
    }

    pub(super) fn design_field(&self, window: &AppWindow, row: usize, field: &str, value: &str) {
        self.design_change(window, false, |spec| {
            if let Some(c) = spec.columns.get_mut(row) {
                match field {
                    "name" => c.name = value.to_owned(),
                    "type" => c.data_type = value.to_owned(),
                    "default" => c.default = value.to_owned(),
                    _ => {},
                }
            }
        });
    }

    pub(super) fn design_flag(&self, window: &AppWindow, row: usize, flag: &str, on: bool) {
        self.design_change(window, false, |spec| {
            if let Some(c) = spec.columns.get_mut(row) {
                match flag {
                    "not-null" => c.nullable = !on,
                    "primary" => {
                        c.primary = on;
                        if on {
                            c.nullable = false;
                        }
                    },
                    _ => {},
                }
            }
        });
    }

    pub(super) fn design_apply(&self, window: &AppWindow) {
        let (statements, production) = {
            let design = self.design.borrow();
            let Some(state) = design.as_ref() else {
                return;
            };
            let Ok(statements) = Self::design_sql(state) else {
                return;
            };
            let production = self
                .store
                .borrow()
                .get(state.server)
                .is_some_and(|p| p.environment == Environment::Prod);
            (statements, production)
        };
        if statements.is_empty() {
            return;
        }
        // A constraint dropped only to be added again with new settings loses nothing.
        let checked: Vec<String> = statements
            .iter()
            .filter(|sql| !designer::readded(sql, &statements))
            .cloned()
            .collect();
        if let Some(found) = (production || crate::prefs::confirm_dev())
            .then(|| risk::assess(&checked, production))
            .flatten()
        {
            self.ask(
                window,
                Pending::ApplyDesign,
                if production {
                    "Change this table on production?"
                } else {
                    "This change removes data"
                },
                &found.reasons,
                "Apply anyway",
            );
            return;
        }
        self.design_apply_confirmed(window);
    }

    pub(super) fn design_apply_confirmed(&self, window: &AppWindow) {
        let Some(state) = self.design.borrow().clone() else {
            return;
        };
        let Ok(mut script) = Self::design_sql(&state) else {
            return;
        };
        let Some(target) = self.target_for(state.server, &state.database) else {
            return;
        };
        // Schema changes are transactional here: all of them, or none.
        script.insert(0, "BEGIN".to_owned());
        script.push("COMMIT".to_owned());
        window.set_design_applying(true);
        let weak = window.as_weak();
        let rollback = target.clone();
        self.backend.run(
            target,
            script,
            Box::new(move |result| on_ui(&weak, move |c, w| c.design_applied(w, result, rollback))),
        );
    }

    pub(super) fn design_applied(
        &self,
        window: &AppWindow,
        result: Result<RunReport, String>,
        target: Target,
    ) {
        window.set_design_applying(false);
        let failure = match &result {
            Err(message) => Some(message.clone()),
            Ok(report) => report.failure().map(|f| match &f.outcome {
                StatementOutcome::Failed { code, message } => {
                    format!(
                        "{} (in: {})",
                        explain(code.as_deref(), message),
                        first_line(&f.sql)
                    )
                },
                StatementOutcome::Done { .. } => String::new(),
            }),
        };
        if let Some(message) = failure {
            self.backend
                .run(target, vec!["ROLLBACK".to_owned()], Box::new(|_| {}));
            window.set_design_problem(format!("Nothing was changed: {message}").into());
            self.toast(
                window,
                "The table was not changed. See the message above the SQL.",
                true,
            );
            return;
        }
        let Some(state) = self.design.borrow().clone() else {
            return;
        };
        let created = state.original.is_none();
        self.toast(
            window,
            &format!(
                "{} {}.{}",
                if created { "Created" } else { "Updated" },
                state.spec.schema,
                state.spec.name
            ),
            false,
        );
        // The navigator and every description of this table are stale now.
        let (server, database) = (state.server, state.database.clone());
        if let Some(old) = &state.original {
            let old_node = Node::Object {
                server,
                database: database.clone(),
                schema: old.schema.clone(),
                name: old.name.clone(),
                kind: ObjectKind::Table,
            };
            self.info.borrow_mut().remove(&old_node.id());
        }
        self.tree.borrow_mut().forget_catalog(server, &database);
        self.catalog_changed(window);
        let db_node = Node::Database {
            server,
            database: database.clone(),
        }
        .id();
        if self.tree.borrow().is_expanded(&db_node)
            && let Some(fetch) = self.tree.borrow_mut().expand(&db_node)
        {
            self.dispatch(window, fetch);
        }
        // Reopen the table as it now is, so further edits diff against the real thing.
        let node = Node::Object {
            server,
            database,
            schema: state.spec.schema.clone(),
            name: state.spec.name.trim().to_owned(),
            kind: ObjectKind::Table,
        };
        self.info.borrow_mut().remove(&node.id());
        self.design_reopen.replace(Some(node.clone()));
        self.load_info(window, &node);
        self.publish(window);
    }
}
