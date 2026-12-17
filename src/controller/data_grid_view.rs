//! The Data screen: browsing a table page by page, sampling, filtering and editing rows.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Controller {
    // ── Data screen ─────────────────────────────────────────────────────────

    pub(super) fn open_data(&self, window: &AppWindow, node: &Node) {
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
        if !kind.has_rows() {
            return;
        }
        if self.data_has_unsaved(window) {
            window.set_screen("datagrid".into());
            return;
        }
        self.data.replace(Some(DataState {
            server: *server,
            database: database.clone(),
            schema: schema.clone(),
            name: name.clone(),
            kind: *kind,
            filter: String::new(),
            sort: None,
            page: 0,
            total: None,
            sample: 0,
            seed: 0,
            edits: EditSet::default(),
        }));
        window.set_data_sample(0);
        self.page.replace(Some(node.clone()));
        window.set_data_tab("data".into());
        self.load_info(window, node);
        self.publish_page(window);
        window.set_data_cell_open(false);
        window.set_data_selected_row(-1);
        window.set_data_selected_col(-1);
        window.set_data_filter(SharedString::new());
        window.set_data_rows(ModelRc::new(VecModel::<GridRow>::default()));
        window.set_data_columns(ModelRc::new(VecModel::<GridColumn>::default()));
        window.set_screen("datagrid".into());
        self.load_data(window);
    }

    pub(super) fn load_data(&self, window: &AppWindow) {
        let Some(state) = self.data.borrow().clone() else {
            self.publish_data(window);
            return;
        };
        let Some(target) = self.target_for(state.server, &state.database) else {
            return;
        };
        let mut from = format!(
            "{}.{}",
            quote_ident(&state.schema),
            quote_ident(&state.name)
        );
        if state.sample > 0 && state.kind == ObjectKind::Table {
            from.push_str(&format!(
                " TABLESAMPLE BERNOULLI ({}) REPEATABLE ({})",
                state.sample, state.seed
            ));
        }
        let filter = state.filter.trim();
        let clause = if filter.is_empty() {
            String::new()
        } else {
            format!(" WHERE {filter}")
        };
        let order = match &state.sort {
            Some((column, desc)) => format!(
                " ORDER BY {}{}",
                quote_ident(column),
                if *desc { " DESC" } else { "" }
            ),
            // Without a sort the pages come in key order, so paging neither repeats nor skips
            // a row; the key is known once the table is described.
            None => {
                let node = Node::Object {
                    server: state.server,
                    database: state.database.clone(),
                    schema: state.schema.clone(),
                    name: state.name.clone(),
                    kind: state.kind,
                };
                match self.info.borrow().get(&node.id()) {
                    Some(Load::Loading) => {
                        self.data_awaits_key.set(true);
                        self.data_loading.set(true);
                        self.publish_data(window);
                        return;
                    },
                    Some(Load::Ready(info)) => key_order(info),
                    _ => String::new(),
                }
            },
        };
        self.data_awaits_key.set(false);
        let statements = vec![
            format!("SELECT count(*) FROM {from}{clause}"),
            format!(
                "SELECT * FROM {from}{clause}{order} LIMIT {} OFFSET {}",
                self.page_size.get(),
                state.page * self.page_size.get()
            ),
        ];
        self.data_loading.set(true);
        window
            .global::<crate::ui::SelectionStore>()
            .set_summary(SharedString::new());
        window.set_data_error(SharedString::new());
        self.publish_data(window);
        let weak = window.as_weak();
        self.backend.run(
            target,
            statements,
            Box::new(move |result| on_ui(&weak, move |c, w| c.data_loaded(w, result))),
        );
    }

    /// The rows could not be read (no SELECT privilege, a bad filter, a lost connection): say
    /// why, and show no rows rather than the ones read earlier, which may belong to another table
    /// or to another filter.
    fn data_failed(&self, window: &AppWindow, message: &str) {
        self.data_result.replace(None);
        if let Some(state) = self.data.borrow_mut().as_mut() {
            state.total = None;
        }
        window.set_data_rows(ModelRc::new(VecModel::<GridRow>::default()));
        window.set_data_columns(ModelRc::new(VecModel::<GridColumn>::default()));
        window.set_data_error(message.into());
        self.publish_data(window);
    }

    pub(super) fn data_loaded(&self, window: &AppWindow, result: Result<RunReport, String>) {
        self.data_loading.set(false);
        // New rows: earlier edits no longer apply to them.
        self.forget_history(Which::Data);
        let report = match result {
            Ok(report) => report,
            Err(message) => {
                self.data_failed(window, &message);
                return;
            },
        };
        if let Some(failed) = report.failure()
            && let StatementOutcome::Failed { message, .. } = &failed.outcome
        {
            self.data_failed(window, message);
            return;
        }
        let total = report.statements.first().and_then(|s| match &s.outcome {
            StatementOutcome::Done { result, .. } => result
                .rows
                .first()
                .and_then(|row| row.first().cloned().flatten())
                .and_then(|n| n.parse::<usize>().ok()),
            StatementOutcome::Failed { .. } => None,
        });
        if let Some(state) = self.data.borrow_mut().as_mut() {
            state.total = total;
        }
        if let Some(StatementOutcome::Done { result, .. }) =
            report.statements.get(1).map(|s| &s.outcome)
        {
            let sort = self.data.borrow().as_ref().and_then(|d| {
                d.sort.as_ref().and_then(|(name, desc)| {
                    result
                        .columns
                        .iter()
                        .position(|c| c == name)
                        .map(|i| (i, *desc))
                })
            });
            let _ = sort;
            self.data_result.replace(Some(result.clone()));
            window.set_data_cell_open(false);
            window.set_data_selected_row(-1);
            window.set_data_selected_col(-1);
            self.render_data(window);
        }
        window.set_status_timing(format_elapsed(report.elapsed()).into());
        self.publish_data(window);
    }

    pub(super) fn publish_data(&self, window: &AppWindow) {
        let data = self.data.borrow();
        let Some(state) = data.as_ref() else {
            // An object without rows (a function, a sequence) still has its page.
            if self.page.borrow().is_none() {
                window.set_data_object_label(SharedString::new());
            }
            return;
        };
        let server = self
            .store
            .borrow()
            .get(state.server)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        window.set_data_object_label(format!("{}.{}", state.schema, state.name).into());
        window.set_data_object_kind(kind_tag(state.kind).into());
        window.set_data_target_label(format!("{server} / {}", state.database).into());
        let first = state.page * self.page_size.get();
        // Loaded rows only: staged new rows are not part of the table yet.
        let shown = self
            .data_result
            .borrow()
            .as_ref()
            .map_or(0, |r| r.rows.len());
        window.set_data_first_row(i32::try_from(first + 1).unwrap_or(i32::MAX));
        let range = match (shown, state.total) {
            (0, Some(0)) => "No rows".to_owned(),
            (0, _) => String::new(),
            (n, Some(total)) => format!(
                "{} to {} of {}",
                group_thousands(first + 1),
                group_thousands(first + n),
                group_thousands(total)
            ),
            (n, None) => format!(
                "{} to {}",
                group_thousands(first + 1),
                group_thousands(first + n)
            ),
        };
        window.set_data_range_label(range.into());
        window.set_data_can_prev(state.page > 0);
        window.set_data_can_next(
            state
                .total
                .is_some_and(|total| first + self.page_size.get() < total),
        );
        window.set_data_loading(self.data_loading.get());
    }

    pub(super) fn data_filter(&self, window: &AppWindow, filter: &str) {
        if self.data_has_unsaved(window) {
            return;
        }
        if let Some(state) = self.data.borrow_mut().as_mut() {
            state.filter = filter.to_owned();
            state.page = 0;
        }
        self.load_data(window);
    }

    pub(super) fn data_page(&self, window: &AppWindow, forward: bool) {
        if self.data_has_unsaved(window) {
            return;
        }
        if let Some(state) = self.data.borrow_mut().as_mut() {
            state.page = if forward {
                state.page + 1
            } else {
                state.page.saturating_sub(1)
            };
        }
        self.load_data(window);
    }

    /// Settings → Rows per page; takes effect at the next load.
    pub fn set_page_size(&self, rows: usize) {
        self.page_size.set(rows.max(1));
        // A page is fetched in one result, so the result cap never cuts one short.
        crate::driver::set_row_cap(crate::driver::row_cap().max(rows));
    }

    /// Settings → Rows kept in the results and scripts kept in History.
    pub fn set_limits(&self, result_rows: usize, history: usize) {
        crate::driver::set_row_cap(if result_rows == 0 {
            0
        } else {
            result_rows.max(self.page_size.get())
        });
        self.history_limit.set(history.max(1));
    }

    pub(super) fn data_open_in_query(&self, window: &AppWindow) {
        let Some(state) = self.data.borrow().clone() else {
            return;
        };
        let filter = state.filter.trim();
        let sql = format!(
            "SELECT *\nFROM {}.{}{}{}\nLIMIT {};\n",
            quote_ident(&state.schema),
            quote_ident(&state.name),
            if filter.is_empty() {
                String::new()
            } else {
                format!("\nWHERE {filter}")
            },
            state
                .sort
                .as_ref()
                .map_or_else(String::new, |(column, desc)| format!(
                    "\nORDER BY {}{}",
                    quote_ident(column),
                    if *desc { " DESC" } else { "" }
                )),
            self.page_size.get()
        );
        self.set_target(state.server, &state.database);
        self.new_tab(window, Some(&state.name), &sql);
        window.set_screen("workspace".into());
        self.publish(window);
    }

    /// Header click on the Data grid: the order is applied by the server, from the first page.
    pub(super) fn data_sort(&self, window: &AppWindow, column: usize) {
        if self.data_has_unsaved(window) {
            return;
        }
        let name = self
            .data_result
            .borrow()
            .as_ref()
            .and_then(|r| r.columns.get(column).cloned());
        let Some(name) = name else {
            return;
        };
        if let Some(state) = self.data.borrow_mut().as_mut() {
            state.sort = match &state.sort {
                Some((current, false)) if *current == name => Some((name, true)),
                Some((current, true)) if *current == name => None,
                _ => Some((name, false)),
            };
            state.page = 0;
        }
        self.load_data(window);
    }

    pub(super) fn data_cell(&self, window: &AppWindow, row: usize, column: usize) {
        let Some((name, kind, value, staged, new_row)) = self.data_value(row, column) else {
            return;
        };
        window.set_data_cell_column(name.as_str().into());
        window.set_data_cell_kind(kind.into());
        window.set_data_cell_null(value.is_none());
        let text: SharedString = value.unwrap_or_default().into();
        window.set_data_cell_value(text.clone());
        super::preview_binary(window, text.as_str());
        window.set_data_cell_draft(text);
        window.set_data_cell_staged(staged);
        window.set_data_cell_new_row(new_row);
        window.set_data_cell_open(true);
    }

    /// A Data grid cell as shown: its column, type, value with staged edits laid over, whether
    /// it is staged, and whether it is in a new row.
    pub(super) fn data_value(
        &self,
        row: usize,
        column: usize,
    ) -> Option<(String, String, Option<String>, bool, bool)> {
        let result = self.data_result.borrow();
        let result = result.as_ref()?;
        let data = self.data.borrow();
        let state = data.as_ref()?;
        let name = result.columns.get(column)?.clone();
        let kind = result.types.get(column).cloned().unwrap_or_default();
        let loaded = result.rows.len();
        let (value, staged, new_row) = if row < loaded {
            let staged = state.edits.updates.get(&(row, column));
            let value = match staged {
                Some(edits::Value::Text(t)) => Some(t.clone()),
                Some(_) => None,
                None => result.rows[row].get(column).cloned().flatten(),
            };
            (value, staged.is_some(), false)
        } else {
            let staged = state
                .edits
                .inserts
                .get(row - loaded)
                .and_then(|r| r.get(column));
            match staged {
                Some(edits::Value::Text(t)) => (Some(t.clone()), true, true),
                Some(edits::Value::Null) => (None, true, true),
                _ => (None, false, true),
            }
        };
        Some((name, kind, value, staged, new_row))
    }

    /// The columns (with cast types) and primary-key positions of the open table, or why it
    /// cannot be edited.
    pub(super) fn data_edit_shape(&self) -> Result<(Vec<edits::Column>, Vec<usize>), String> {
        let data = self.data.borrow();
        let state = data.as_ref().ok_or_else(String::new)?;
        if state.kind != ObjectKind::Table {
            return Err("Read-only: views cannot be edited".to_owned());
        }
        if self.server_read_only(state.server) {
            return Err("Read-only connection".to_owned());
        }
        let node = Node::Object {
            server: state.server,
            database: state.database.clone(),
            schema: state.schema.clone(),
            name: state.name.clone(),
            kind: state.kind,
        };
        let info = self.info.borrow();
        let Some(Load::Ready(info)) = info.get(&node.id()) else {
            return Err("Loading table details…".to_owned());
        };
        if let Some(mine) = &info.my_privileges
            && !mine
                .iter()
                .any(|p| matches!(p.as_str(), "INSERT" | "UPDATE" | "DELETE"))
        {
            return Err(format!(
                "Read-only: your role may only {} this table",
                mine.join(", ")
            ));
        }
        let result = self.data_result.borrow();
        let result = result.as_ref().ok_or_else(String::new)?;
        let columns: Vec<edits::Column> = result
            .columns
            .iter()
            .map(|name| edits::Column {
                name: name.clone(),
                data_type: info
                    .columns
                    .iter()
                    .find(|c| c.name == *name)
                    .map_or_else(|| "text".to_owned(), |c| c.data_type.clone()),
            })
            .collect();
        let key: Vec<usize> = info
            .constraints
            .iter()
            .find(|c| c.kind == "PRIMARY KEY")
            .map(|pk| {
                pk.columns
                    .iter()
                    .filter_map(|k| result.columns.iter().position(|c| c == k))
                    .collect()
            })
            .unwrap_or_default();
        if key.is_empty() {
            return Err("Read-only: this table has no primary key".to_owned());
        }
        Ok((columns, key))
    }

    /// Draw the Data grid: loaded rows with staged edits laid over them, then new rows.
    pub(super) fn render_data(&self, window: &AppWindow) {
        let Some(result) = self.data_result.borrow().clone() else {
            return;
        };
        let data = self.data.borrow();
        let Some(state) = data.as_ref() else {
            return;
        };
        let edits = &state.edits;
        let flags = self.data_fk_flags(&result.columns);
        window.set_data_fk_columns(ModelRc::new(VecModel::from(flags)));
        let mut shown = result.clone();
        let width = result.columns.len();
        let mut states: Vec<Vec<&'static str>> = vec![vec![""; width]; result.rows.len()];
        for (r, row) in shown.rows.iter_mut().enumerate() {
            if edits.deletes.contains(&r) {
                states[r] = vec!["deleted"; width];
                continue;
            }
            for (c, cell) in row.iter_mut().enumerate() {
                match edits.updates.get(&(r, c)) {
                    Some(edits::Value::Text(t)) => {
                        *cell = Some(t.clone());
                        states[r][c] = "edited";
                    },
                    Some(edits::Value::Null) => {
                        *cell = None;
                        states[r][c] = "edited";
                    },
                    _ => {},
                }
            }
        }
        for new in &edits.inserts {
            shown.rows.push(
                new.iter()
                    .map(|v| match v {
                        edits::Value::Text(t) => Some(t.clone()),
                        _ => None,
                    })
                    .collect(),
            );
            states.push(
                new.iter()
                    .map(|v| {
                        if *v == edits::Value::Default {
                            "default"
                        } else {
                            "new"
                        }
                    })
                    .collect(),
            );
        }
        let sort = state.sort.as_ref().and_then(|(name, desc)| {
            result
                .columns
                .iter()
                .position(|c| c == name)
                .map(|i| (i, *desc))
        });
        let pending = edits.count();
        drop(data);
        let widths = self.widths(Which::Data);
        let (mut columns, _, mut rows) = grid(&shown, self.page_size.get() + 1_000, sort, &widths);
        let width_px = self.hide_columns(window, Which::Data, &mut columns);
        for (row, row_states) in rows.iter_mut().zip(&states) {
            for (c, st) in row_states.iter().enumerate() {
                if let Some(mut cell) = row.cells.row_data(c) {
                    cell.state = (*st).into();
                    row.cells.set_row_data(c, cell);
                }
            }
        }
        window.set_data_columns(ModelRc::new(VecModel::from(columns)));
        window.set_data_columns_width(width_px);
        window.set_data_rows(ModelRc::new(VecModel::from(rows)));
        window.set_data_pending(i32::try_from(pending).unwrap_or(i32::MAX));
        match self.data_edit_shape() {
            Ok(_) => {
                window.set_data_editable(true);
                window.set_data_read_only_reason(SharedString::new());
            },
            Err(reason) => {
                window.set_data_editable(false);
                window.set_data_read_only_reason(reason.into());
            },
        }
    }

    /// Run `change` on the staged edits, then redraw (keeping the cell panel in step).
    pub(super) fn edit_data(
        &self,
        window: &AppWindow,
        change: impl FnOnce(&mut EditSet, &[Vec<Option<String>>], usize),
    ) {
        if self.data_edit_shape().is_err() {
            return;
        }
        let loaded = self
            .data_result
            .borrow()
            .as_ref()
            .map(|r| r.rows.clone())
            .unwrap_or_default();
        let width = self
            .data_result
            .borrow()
            .as_ref()
            .map_or(0, |r| r.columns.len());
        if let Some(state) = self.data.borrow_mut().as_mut() {
            self.remember(Which::Data, &state.edits);
            change(&mut state.edits, &loaded, width);
        }
        window.set_data_error(SharedString::new());
        self.render_data(window);
        self.publish_data(window);
        let (row, col) = (
            window.get_data_selected_row(),
            window.get_data_selected_col(),
        );
        if window.get_data_cell_open()
            && let (Ok(row), Ok(col)) = (usize::try_from(row), usize::try_from(col))
        {
            self.data_cell(window, row, col);
        }
    }

    pub(super) fn selected_data_cell(window: &AppWindow) -> Option<(usize, usize)> {
        Some((
            usize::try_from(window.get_data_selected_row()).ok()?,
            usize::try_from(window.get_data_selected_col()).ok()?,
        ))
    }

    pub(super) fn data_cell_set(&self, window: &AppWindow, value: edits::Value) {
        let Some((row, col)) = Self::selected_data_cell(window) else {
            return;
        };
        self.edit_data(window, |edits, loaded, _| {
            edits.set(loaded, row, col, value)
        });
    }

    /// An inline edit kept in the grid: stage it for that cell.
    pub(super) fn data_cell_commit(&self, window: &AppWindow, row: usize, col: usize, text: &str) {
        let value = edits::Value::Text(text.to_owned());
        self.edit_data(window, |edits, loaded, _| {
            edits.set(loaded, row, col, value)
        });
    }

    pub(super) fn data_cell_revert(&self, window: &AppWindow) {
        let Some((row, col)) = Self::selected_data_cell(window) else {
            return;
        };
        self.edit_data(window, |edits, loaded, _| {
            if row < loaded.len() {
                edits.updates.remove(&(row, col));
            } else {
                edits.set(loaded, row, col, edits::Value::Default);
            }
        });
    }

    pub(super) fn data_add_row(&self, window: &AppWindow) {
        self.edit_data(window, |edits, _, width| edits.add_row(width));
        // Select the first cell of the new row, ready for typing.
        let loaded = self
            .data_result
            .borrow()
            .as_ref()
            .map_or(0, |r| r.rows.len());
        let inserts = self
            .data
            .borrow()
            .as_ref()
            .map_or(0, |d| d.edits.inserts.len());
        let row = loaded + inserts.saturating_sub(1);
        window.set_data_selected_row(i32::try_from(row).unwrap_or(-1));
        window.set_data_selected_col(0);
        // Typing fills the cell in place; the value panel stays closed unless it was open.
        if window.get_data_cell_open() {
            self.data_cell(window, row, 0);
        }
    }

    /// Mark rows `first..=last` for deletion (or unmark them); new rows in the range go away.
    pub(super) fn data_delete_row(&self, window: &AppWindow, first: usize, last: usize) {
        self.edit_data(window, |edits, loaded, _| {
            // Highest first, so removing an unsaved new row does not shift the ones before it.
            for row in (first..=last).rev() {
                edits.toggle_delete(loaded.len(), row);
            }
        });
    }

    /// All rows, or a fresh random sample of `percent` (paging stays inside the same draw).
    pub(super) fn data_pick_sample(&self, window: &AppWindow, percent: i32) {
        if self.data_has_unsaved(window) {
            window.set_data_sample(
                self.data
                    .borrow()
                    .as_ref()
                    .map_or(0, |d| i32::try_from(d.sample).unwrap_or(0)),
            );
            return;
        }
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.subsec_nanos() % 1_000_000);
        if let Some(state) = self.data.borrow_mut().as_mut() {
            state.sample = u32::try_from(percent).unwrap_or(0);
            state.seed = seed;
            state.page = 0;
        }
        window.set_data_sample(percent);
        self.load_data(window);
    }

    pub(super) fn data_discard(&self, window: &AppWindow) {
        self.forget_history(Which::Data);
        if let Some(state) = self.data.borrow_mut().as_mut() {
            state.edits = EditSet::default();
        }
        window.set_data_cell_open(false);
        // A failed save's message is about the edits just thrown away.
        window.set_data_error("".into());
        self.render_data(window);
        self.publish_data(window);
    }

    /// The unsaved-changes guard: navigation that would throw edits away is refused, with the
    /// reason shown where the user is looking.
    pub(super) fn data_has_unsaved(&self, window: &AppWindow) -> bool {
        let pending = self.data.borrow().as_ref().map_or(0, |d| d.edits.count());
        if pending > 0 {
            window.set_data_error(
                format!(
                    "{} unsaved change{}. Save or discard {} first.",
                    pending,
                    if pending == 1 { "" } else { "s" },
                    if pending == 1 { "it" } else { "them" }
                )
                .into(),
            );
        }
        pending > 0
    }

    pub(super) fn data_save(&self, window: &AppWindow) {
        // ⌘S / Ctrl+S with nothing staged, or while a save is under way, does nothing.
        if self
            .data
            .borrow()
            .as_ref()
            .is_none_or(|d| d.edits.count() == 0)
            || window.get_data_saving()
        {
            return;
        }
        let production = self.data.borrow().as_ref().is_some_and(|d| {
            self.store
                .borrow()
                .get(d.server)
                .is_some_and(|p| p.environment == Environment::Prod)
        });
        if production {
            let count = self.data.borrow().as_ref().map_or(0, |d| d.edits.count());
            let table = self
                .data
                .borrow()
                .as_ref()
                .map(|d| format!("{}.{}", d.schema, d.name))
                .unwrap_or_default();
            self.ask(
                window,
                Pending::SaveData,
                "Save these changes to production?",
                &[format!(
                    "{count} row{} of {table} on a production server",
                    if count == 1 { "" } else { "s" }
                )],
                "Save to production",
            );
            return;
        }
        self.data_save_confirmed(window);
    }

    pub(super) fn data_save_confirmed(&self, window: &AppWindow) {
        let Ok((columns, key)) = self.data_edit_shape() else {
            return;
        };
        let Some(state) = self.data.borrow().clone() else {
            return;
        };
        let loaded = self
            .data_result
            .borrow()
            .as_ref()
            .map(|r| r.rows.clone())
            .unwrap_or_default();
        let table = format!(
            "{}.{}",
            quote_ident(&state.schema),
            quote_ident(&state.name)
        );
        let statements = match state.edits.statements(&table, &columns, &key, &loaded) {
            Ok(statements) if statements.is_empty() => return,
            Ok(statements) => statements,
            Err(message) => {
                window.set_data_error(message.into());
                return;
            },
        };
        let Some(target) = self.target_for(state.server, &state.database) else {
            return;
        };
        // Inside the user's own open transaction the changes join it; otherwise they get one
        // of their own, so a failure part-way leaves the table exactly as it was.
        let joins_open_txn = self.txn.get() != TxnState::Idle
            && self
                .target
                .borrow()
                .as_ref()
                .is_some_and(|(s, d)| *s == state.server && *d == state.database);
        let mut script = statements;
        if !joins_open_txn {
            script.insert(0, "BEGIN".to_owned());
            script.push("COMMIT".to_owned());
        }
        window.set_data_saving(true);
        let weak = window.as_weak();
        let rollback_target = target.clone();
        self.backend.run(
            target,
            script,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    c.data_saved(w, result, joins_open_txn, rollback_target);
                });
            }),
        );
    }

    pub(super) fn data_saved(
        &self,
        window: &AppWindow,
        result: Result<RunReport, String>,
        joined_txn: bool,
        target: Target,
    ) {
        window.set_data_saving(false);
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
            if !joined_txn {
                // The transaction this save opened is now failed; close it so the session is
                // usable again. Nothing it did is kept.
                self.backend
                    .run(target, vec!["ROLLBACK".to_owned()], Box::new(|_| {}));
                window.set_data_error(format!("Nothing was saved: {message}").into());
            } else {
                window.set_data_error(
                    format!("Not saved, and your open transaction has failed: {message}").into(),
                );
            }
            if let Ok(report) = result {
                self.txn.set(if joined_txn {
                    report.txn
                } else {
                    TxnState::Idle
                });
            }
            self.publish_target(window);
            return;
        }
        if let Ok(report) = &result {
            self.txn.set(report.txn);
        }
        let saved = self.data.borrow().as_ref().map_or(0, |d| d.edits.count());
        self.toast(
            window,
            &format!("Saved {saved} row{}", if saved == 1 { "" } else { "s" }),
            false,
        );
        if let Some(state) = self.data.borrow_mut().as_mut() {
            state.edits = EditSet::default();
            // Row counts in the inspector are stale now.
            let node = Node::Object {
                server: state.server,
                database: state.database.clone(),
                schema: state.schema.clone(),
                name: state.name.clone(),
                kind: state.kind,
            };
            self.info.borrow_mut().remove(&node.id());
        }
        if let Some(node) = self.selection.borrow().clone() {
            self.load_info(window, &node);
        }
        self.publish_target(window);
        self.load_data(window);
    }
}

/// ` ORDER BY` the primary key of `info`, or nothing when the table has none.
fn key_order(info: &crate::backend::ObjectInfo) -> String {
    info.constraints
        .iter()
        .find(|c| c.kind == "PRIMARY KEY" && !c.columns.is_empty())
        .map_or_else(String::new, |pk| {
            format!(
                " ORDER BY {}",
                pk.columns
                    .iter()
                    .map(|c| quote_ident(c))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}
