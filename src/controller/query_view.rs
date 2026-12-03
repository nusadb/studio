//! The Query screen: the editor and completion, running scripts, result parts, query tabs
//! and the Query grid's ordering and cells.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Controller {
    // ── Query screen ────────────────────────────────────────────────────────

    pub(super) fn replace_sql(&self, window: &AppWindow, sql: &str) {
        self.sql.replace(sql.to_owned());
        window.set_sql_text(sql.into());
        publish_editor(window, sql);
    }

    pub(super) fn sql_edited(&self, window: &AppWindow, text: &str, caret: usize) {
        self.caret.set(caret);
        let was_dirty = self.tab_dirty(self.active_tab.get());
        self.sql.replace(text.to_owned());
        if self.tab_dirty(self.active_tab.get()) != was_dirty {
            self.publish_tabs(window);
        }
        publish_editor(window, text);
        self.prefetch_columns(window, text);
        // Suggest while a name is being typed: after two characters, or right after `table.`.
        let word = complete::word_at(text, caret);
        let typing_name = caret > 0
            && text[..caret]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.');
        if crate::prefs::suggest()
            && typing_name
            && (word.prefix.chars().count() >= 2 || word.qualifier.is_some())
        {
            self.show_completions(window, text, caret);
        } else {
            self.close_completions(window);
        }
    }

    /// Everything the editor can complete in the current database.
    pub(super) fn vocabulary(&self) -> complete::Vocabulary {
        let mut vocab = complete::Vocabulary::default();
        let Some((server, database)) = self.target.borrow().clone() else {
            return vocab;
        };
        if let Some(catalog) = self.tree.borrow().catalog(server, &database) {
            for o in &catalog.objects {
                if o.kind.has_rows() && o.schema != "information_schema" {
                    vocab.relations.push((
                        o.schema.clone(),
                        o.name.clone(),
                        o.kind == ObjectKind::View,
                    ));
                }
            }
        }
        for (key, load) in self.info.borrow().iter() {
            if let (
                Some(Node::Object {
                    server: s,
                    database: d,
                    name,
                    ..
                }),
                Load::Ready(info),
            ) = (Node::parse(key), load)
                && s == server
                && d == database
            {
                for c in &info.columns {
                    vocab.columns.push((
                        name.clone(),
                        c.name.clone(),
                        short_type(&c.data_type).to_owned(),
                    ));
                }
            }
        }
        vocab
    }

    /// Describe the tables the script names, so their columns can be completed.
    pub(super) fn prefetch_columns(&self, window: &AppWindow, text: &str) {
        let Some((server, database)) = self.target.borrow().clone() else {
            return;
        };
        let wanted = complete::referenced_tables(text);
        let objects: Vec<_> = self
            .tree
            .borrow()
            .catalog(server, &database)
            .map(|c| {
                c.objects
                    .iter()
                    .filter(|o| {
                        o.kind.has_rows() && wanted.iter().any(|w| w.eq_ignore_ascii_case(&o.name))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for o in objects {
            let node = Node::Object {
                server,
                database: database.clone(),
                schema: o.schema,
                name: o.name,
                kind: o.kind,
            };
            self.load_info(window, &node);
        }
    }

    pub(super) fn show_completions(&self, window: &AppWindow, text: &str, caret: usize) {
        let (word, list) = complete::suggest(text, caret, &self.vocabulary(), 30);
        if list.is_empty() {
            self.close_completions(window);
            return;
        }
        let (line, col) = complete::line_col(text, word.start);
        let rows: Vec<CompletionRow> = list
            .iter()
            .map(|s| CompletionRow {
                label: s.label.as_str().into(),
                kind: s.kind.into(),
                detail: s.detail.as_str().into(),
            })
            .collect();
        window.set_completion_line(i32::try_from(line).unwrap_or(0));
        window.set_completion_col(i32::try_from(col).unwrap_or(0));
        window.set_completion_index(0);
        window.set_completions(ModelRc::new(VecModel::from(rows)));
        self.completion.replace(Some((word, caret, list)));
    }

    pub(super) fn close_completions(&self, window: &AppWindow) {
        if self.completion.borrow_mut().take().is_some() {
            window.set_completions(ModelRc::default());
        }
    }

    pub(super) fn accept_completion(&self, window: &AppWindow, index: usize) {
        let Some((word, caret, list)) = self.completion.borrow_mut().take() else {
            return;
        };
        window.set_completions(ModelRc::default());
        let Some(choice) = list.get(index) else {
            return;
        };
        let text = self.sql.borrow().clone();
        let (next, at) = match complete::snippet(&choice.label).filter(|_| choice.kind == "snippet")
        {
            Some((body, offset)) => {
                let (next, _) = complete::apply(&text, &word, caret, &body);
                (next, word.start + offset)
            },
            None => complete::apply(&text, &word, caret, &choice.label),
        };
        self.sql.replace(next.clone());
        window.set_sql_text(next.as_str().into());
        publish_editor(window, &next);
        self.move_caret(window, at, None);
    }

    /// Put the editor's caret at byte `at`, selecting up to `end` when given.
    pub(super) fn move_caret(&self, window: &AppWindow, at: usize, end: Option<usize>) {
        self.move_caret_with(window, at, end, false);
    }

    /// As `move_caret`; with `focus`, a selection also takes the keyboard (an edit command
    /// rather than a find match, which leaves it in the find box).
    pub(super) fn move_caret_with(
        &self,
        window: &AppWindow,
        at: usize,
        end: Option<usize>,
        focus: bool,
    ) {
        window.set_caret_focus(focus);
        self.caret.set(at);
        window.set_select_end(end.map_or(-1, |e| i32::try_from(e).unwrap_or(-1)));
        window.set_caret_target(i32::try_from(at).unwrap_or(0));
        self.caret_serial
            .set(self.caret_serial.get().wrapping_add(1));
        window.set_caret_serial(self.caret_serial.get());
        // Bring it into view: line and column (in characters) of byte `at`.
        let text = self.sql.borrow();
        let before = &text[..at.min(text.len())];
        let line = before.matches('\n').count();
        let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count());
        window.set_reveal_line(i32::try_from(line).unwrap_or(0));
        window.set_reveal_col(i32::try_from(col).unwrap_or(0));
        window.set_reveal_serial(self.caret_serial.get());
    }

    /// Keep the caret at byte `at` in view as it moves (typing, arrows, End), scrolling the
    /// editor sideways or down only when it would leave the visible area.
    pub(super) fn reveal_at(&self, window: &AppWindow, at: usize) {
        let text = self.sql.borrow();
        let at = at.min(text.len());
        if !text.is_char_boundary(at) {
            return;
        }
        let before = &text[..at];
        let line = before.matches('\n').count();
        let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count());
        window.set_reveal_line(i32::try_from(line).unwrap_or(0));
        window.set_reveal_col(i32::try_from(col).unwrap_or(0));
        window.set_reveal_serial(window.get_reveal_serial().wrapping_add(1));
        window.set_caret_place(format!("Ln {}, Col {}", line + 1, col + 1).into());
    }

    pub(super) fn current_target(&self) -> Option<Target> {
        let (server, database) = self.target.borrow().clone()?;
        let live = self
            .store
            .borrow()
            .get(server)
            .is_some_and(|p| p.status == ConnectionStatus::Connected);
        if !live {
            return None;
        }
        self.target_for(server, &database)
    }

    pub(super) fn run(&self, window: &AppWindow, kind: RunKind, statements: Vec<String>) {
        if self.running.get() || statements.is_empty() {
            return;
        }
        crate::progress::start(statements.len());
        window.set_run_done(0);
        window.set_run_total(i32::try_from(statements.len()).unwrap_or(i32::MAX));
        // A new result would replace the one with staged edits.
        if kind == RunKind::Script && self.result_has_unsaved(window) {
            return;
        }
        let Some(target) = self.current_target() else {
            return;
        };
        // Settings › Manual commit: the first script opens a transaction that stays open
        // until Commit or Rollback.
        let mut statements = statements;
        if kind == RunKind::Script
            && crate::prefs::manual_commit()
            && self.txn.get() == TxnState::Idle
        {
            statements.insert(0, "BEGIN".to_owned());
        }
        self.running.set(true);
        self.publish_target(window);
        self.publish_tabs(window);
        let weak = window.as_weak();
        let database = target.database.clone();
        let server = target.server;
        let tab = self.active_tab.get();
        self.backend.run(
            target,
            statements,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    c.route_run(w, tab, kind, server, database, result)
                });
            }),
        );
    }

    /// Deliver a finished run to the tab it was started from: straight to the window if that
    /// tab is showing, otherwise kept until it is.
    pub(super) fn route_run(
        &self,
        window: &AppWindow,
        tab: u32,
        kind: RunKind,
        server: u32,
        database: String,
        result: Result<RunReport, String>,
    ) {
        if tab == self.active_tab.get() {
            self.finish_run(window, kind, server, &database, result);
            self.publish_tabs(window);
            return;
        }
        if let Ok(report) = &result {
            // The session's transaction state is real now, whichever tab is showing.
            if self
                .target
                .borrow()
                .as_ref()
                .is_some_and(|(s, d)| *s == server && *d == database)
            {
                self.txn.set(report.txn);
                self.publish_target(window);
            }
        }
        if let Some(entry) = self.tabs.borrow_mut().iter_mut().find(|t| t.id == tab) {
            entry.running = false;
            entry.deferred = Some(Deferred {
                kind,
                server,
                database,
                result,
            });
        }
        self.publish_tabs(window);
    }

    // ── Tabs ────────────────────────────────────────────────────────────────

    /// Copy the active tab's live state into its entry.
    pub(super) fn stash_active(&self, window: &AppWindow) {
        let id = self.active_tab.get();
        let mut tabs = self.tabs.borrow_mut();
        let Some(tab) = tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        tab.sql = self.sql.borrow().clone();
        tab.target = self.target.borrow().clone();
        tab.running = self.running.get();
        tab.result = self.query_result.borrow().clone();
        tab.sort = self.query_sort.get();
        tab.result_sql = self.query_sql.borrow().clone();
        tab.result_edit = self.result_edit.borrow().clone();
        tab.parts = self.parts.borrow().clone();
        tab.part = self.part.get();
        tab.columns = window.get_grid_columns();
        tab.columns_width = window.get_grid_columns_width();
        tab.rows = window.get_grid_rows();
        tab.messages = window.get_messages();
        tab.json = window.get_json_text();
        tab.plan = window.get_plan_rows();
        tab.summary = window.get_result_summary();
        tab.rows_note = window.get_rows_note();
        tab.has_error = window.get_has_error();
        tab.result_tab = window.get_result_tab();
        tab.status_rows = window.get_status_rows();
        tab.status_timing = window.get_status_timing();
    }

    /// Make tab `id` the one showing.
    pub(super) fn activate_tab(&self, window: &AppWindow, id: u32) {
        if !self.tabs.borrow().iter().any(|t| t.id == id) {
            return;
        }
        if id != self.active_tab.get() {
            self.stash_active(window);
        }
        self.active_tab.set(id);
        let deferred = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.iter_mut().find(|t| t.id == id) else {
                return;
            };
            self.sql.replace(tab.sql.clone());
            let target_changed = *self.target.borrow() != tab.target;
            self.target.replace(tab.target.clone());
            if target_changed {
                self.txn.set(TxnState::Idle);
            }
            self.running.set(tab.running);
            self.query_result.replace(tab.result.clone());
            self.query_sort.set(tab.sort);
            self.query_sql.replace(tab.result_sql.clone());
            self.result_edit.replace(tab.result_edit.clone());
            self.parts.replace(tab.parts.clone());
            self.part.set(tab.part);
            window.set_grid_columns(tab.columns.clone());
            window.set_grid_columns_width(tab.columns_width);
            window.set_grid_rows(tab.rows.clone());
            window.set_messages(tab.messages.clone());
            window.set_json_text(tab.json.clone());
            window.set_plan_rows(tab.plan.clone());
            window.set_result_summary(tab.summary.clone());
            window.set_rows_note(tab.rows_note.clone());
            window.set_has_error(tab.has_error);
            window.set_result_tab(tab.result_tab.clone());
            window.set_status_rows(tab.status_rows.clone());
            window.set_status_timing(tab.status_timing.clone());
            tab.deferred.take()
        };
        window.set_cell_open(false);
        window.set_grid_selected_row(-1);
        window.set_grid_selected_col(-1);
        let sql = self.sql.borrow().clone();
        window.set_sql_text(sql.as_str().into());
        publish_editor(window, &sql);
        window.set_results_error(SharedString::new());
        self.forget_history(Which::Query);
        self.result_shape_refresh(window);
        self.publish_parts(window);
        if let Some(done) = deferred {
            self.finish_run(window, done.kind, done.server, &done.database, done.result);
        }
        self.publish_tabs(window);
        self.publish(window);
    }

    /// The open tabs, to remember for the next start.
    pub fn session(&self, window: &AppWindow) -> crate::session::Session {
        self.stash_active(window);
        let tabs = self.tabs.borrow();
        crate::session::Session {
            active: tabs
                .iter()
                .position(|t| t.id == self.active_tab.get())
                .unwrap_or(0),
            tabs: tabs
                .iter()
                .map(|t| crate::session::SavedTab {
                    title: t.title.clone(),
                    sql: t.sql.clone(),
                    path: t.path.clone(),
                    server: t.target.as_ref().map(|(s, _)| *s),
                    database: t
                        .target
                        .as_ref()
                        .map(|(_, d)| d.clone())
                        .unwrap_or_default(),
                })
                .collect(),
        }
    }

    /// Reopen the tabs of the last session in place of the empty first tab.
    pub fn restore_session(&self, window: &AppWindow, session: crate::session::Session) {
        if session.tabs.is_empty() {
            return;
        }
        let known = |s: u32| self.store.borrow().get(s).is_some();
        let mut tabs = Vec::new();
        for (i, saved) in session.tabs.into_iter().enumerate() {
            let id = u32::try_from(i).unwrap_or(0) + 1;
            let mut tab = QueryTab::new(id, saved.title);
            tab.sql = saved.sql;
            tab.target = saved
                .server
                .filter(|s| known(*s) && !saved.database.is_empty())
                .map(|s| (s, saved.database.clone()));
            // A file tab compares against the file as it is now, so edits made before closing
            // still show as unsaved.
            if let Some(path) = saved.path {
                tab.saved = std::fs::read_to_string(&path).ok();
                tab.path = Some(path);
            }
            tabs.push(tab);
        }
        let count = u32::try_from(tabs.len()).unwrap_or(1);
        let active = u32::try_from(session.active.min(tabs.len() - 1)).unwrap_or(0) + 1;
        self.tabs.replace(tabs);
        self.next_tab.set(count + 1);
        self.activate_tab_fresh(window, active);
    }

    /// Open a new tab, optionally with `sql` and a title, and show it.
    pub(super) fn new_tab(&self, window: &AppWindow, title: Option<&str>, sql: &str) {
        let id = self.next_tab.get();
        self.next_tab.set(id + 1);
        // "Query n" takes the lowest number no open tab uses, so closing tabs frees numbers.
        let title = title.map_or_else(
            || {
                let used: Vec<String> =
                    self.tabs.borrow().iter().map(|t| t.title.clone()).collect();
                let n = (1..)
                    .find(|n| !used.iter().any(|t| *t == format!("Query {n}")))
                    .unwrap_or(1);
                format!("Query {n}")
            },
            str::to_owned,
        );
        let mut tab = QueryTab::new(id, title);
        tab.sql = sql.to_owned();
        // A new tab starts on the database the user is working in.
        tab.target = self.target.borrow().clone();
        self.stash_active(window);
        self.tabs.borrow_mut().push(tab);
        self.activate_tab(window, id);
        // A new tab is for typing: the editor takes the keyboard, caret at the end.
        let end = self.sql.borrow().len();
        self.move_caret(window, end, None);
    }

    pub(super) fn close_tab(&self, window: &AppWindow, id: u32) {
        let (index, count) = {
            let tabs = self.tabs.borrow();
            (tabs.iter().position(|t| t.id == id), tabs.len())
        };
        let Some(index) = index else {
            return;
        };
        if count == 1 {
            // The last tab closes too: the Query screen then shows "No query open".
            self.tabs.borrow_mut().clear();
            self.active_tab.set(u32::MAX);
            self.sql.replace(String::new());
            window.set_sql_text(SharedString::new());
            publish_editor(window, "");
            self.query_result.replace(None);
            self.result_edit.replace(None);
            self.parts.replace(Vec::new());
            self.publish_parts(window);
            window.set_cell_open(false);
            window.set_grid_columns(ModelRc::new(VecModel::<GridColumn>::default()));
            window.set_grid_rows(ModelRc::new(VecModel::<GridRow>::default()));
            window.set_messages(ModelRc::default());
            window.set_json_text(SharedString::new());
            window.set_plan_rows(ModelRc::default());
            window.set_result_summary(SharedString::new());
            window.set_rows_note(SharedString::new());
            window.set_status_rows(SharedString::new());
            window.set_status_timing(SharedString::new());
            window.set_result_tab("results".into());
            self.chart_reset(window);
            self.publish_tabs(window);
            self.publish(window);
            return;
        }
        let was_active = id == self.active_tab.get();
        self.tabs.borrow_mut().remove(index);
        if was_active {
            let next = {
                let tabs = self.tabs.borrow();
                tabs[index.min(tabs.len() - 1)].id
            };
            // The closed tab's state is gone; make sure activation does not stash it back.
            self.active_tab.set(next);
            self.activate_tab_fresh(window, next);
        } else {
            self.publish_tabs(window);
        }
    }

    /// Activate without stashing the current (already removed) tab.
    pub(super) fn activate_tab_fresh(&self, window: &AppWindow, id: u32) {
        self.active_tab.set(u32::MAX);
        self.activate_tab(window, id);
    }

    pub(super) fn publish_tabs(&self, window: &AppWindow) {
        let active = self.active_tab.get();
        let store = self.store.borrow();
        let rows: Vec<QueryTabRow> = self
            .tabs
            .borrow()
            .iter()
            .map(|t| {
                let is_active = t.id == active;
                let target = if is_active {
                    self.target.borrow().clone()
                } else {
                    t.target.clone()
                };
                let running = if is_active {
                    self.running.get()
                } else {
                    t.running
                };
                QueryTabRow {
                    id: i32::try_from(t.id).unwrap_or(-1),
                    title: t.title.as_str().into(),
                    target: target
                        .and_then(|(s, d)| store.get(s).map(|p| format!("{} / {d}", p.name)))
                        .unwrap_or_default()
                        .into(),
                    active: is_active,
                    running,
                    unseen: t.deferred.is_some(),
                    dirty: self.tab_dirty(t.id),
                }
            })
            .collect();
        window.set_query_tabs(ModelRc::new(VecModel::from(rows)));
    }

    pub(super) fn run_script(&self, window: &AppWindow) {
        let statements = split_statements(&self.sql.borrow());
        self.run_statements(window, statements);
    }

    /// The part of the script the caret points at: the selection when there is one, otherwise
    /// the statement under the caret. Offsets are bytes into the editor's text.
    pub(super) fn current_part(&self, cursor: i32, anchor: i32) -> Vec<String> {
        let sql = self.sql.borrow();
        let (Ok(cursor), Ok(anchor)) = (usize::try_from(cursor), usize::try_from(anchor)) else {
            return Vec::new();
        };
        let (a, b) = (
            cursor.min(anchor).min(sql.len()),
            cursor.max(anchor).min(sql.len()),
        );
        if a != b && sql.is_char_boundary(a) && sql.is_char_boundary(b) {
            return split_statements(&sql[a..b]);
        }
        crate::sql_split::statement_at(&sql, cursor)
            .into_iter()
            .collect()
    }

    /// ⌘↩ / Ctrl+Enter: run the selection, or the statement at the caret.
    pub(super) fn run_current(&self, window: &AppWindow, cursor: i32, anchor: i32) {
        let statements = self.current_part(cursor, anchor);
        self.run_statements(window, statements);
    }

    pub(super) fn run_statements(&self, window: &AppWindow, statements: Vec<String>) {
        if statements.is_empty() {
            window.set_messages(ModelRc::new(VecModel::from(vec![MessageRow {
                ok: false,
                title: "Nothing to run. The editor holds only comments.".into(),
                detail: SharedString::new(),
                time: SharedString::new(),
            }])));
            window.set_result_tab("messages".into());
            return;
        }
        // `:name` parameters are asked for first.
        let names = crate::params::find(&statements.join("\n"));
        if !names.is_empty() {
            self.ask_params(window, statements, names, Vec::new());
            return;
        }
        self.run_checked(window, statements);
    }

    /// Run a script whose parameters are bound, asking first if it can destroy data.
    pub(super) fn run_checked(&self, window: &AppWindow, statements: Vec<String>) {
        let production = self.target_is_production();
        if let Some(found) = (production || crate::prefs::confirm_dev())
            .then(|| risk::assess(&statements, production))
            .flatten()
        {
            self.ask(
                window,
                Pending::Run(RunKind::Script, statements),
                if production {
                    "Run this on a production server?"
                } else {
                    "This script can destroy data"
                },
                &found.reasons,
                "Run anyway",
            );
            return;
        }
        self.run(window, RunKind::Script, statements);
    }

    /// Whether the editor's target server is tagged production.
    pub(super) fn target_is_production(&self) -> bool {
        let target = self.target.borrow();
        let store = self.store.borrow();
        target
            .as_ref()
            .and_then(|(s, _)| store.get(*s))
            .is_some_and(|p| p.environment == Environment::Prod)
    }

    /// Open the confirmation dialog for `action`. A reason that is a SQL statement is shown
    /// in the code font; plain sentences are not.
    pub(super) fn ask(
        &self,
        window: &AppWindow,
        action: Pending,
        title: &str,
        reasons: &[String],
        accept: &str,
    ) {
        let on = |server: u32, database: &str, tail: &str| {
            self.store
                .borrow()
                .get(server)
                .map(|p| format!("On {} / {database}. {tail}", p.name))
                .unwrap_or_default()
        };
        let subtitle = match &action {
            // Closing an edited script touches no database; say what does happen instead.
            Pending::CloseTab(id) if self.tab_dirty(*id) => {
                "The file on disk keeps its last saved version.".to_owned()
            },
            Pending::CloseTab(_)
            | Pending::Quit
            | Pending::Disconnect(_)
            | Pending::RemoveServer(_) => String::new(),
            Pending::RunScript(server, database) => {
                on(*server, database, "This cannot be undone once committed.")
            },
            Pending::Destroy(node, _) => on(
                node.server(),
                node.database().unwrap_or_default(),
                "This cannot be undone.",
            ),
            _ => self
                .target
                .borrow()
                .clone()
                .map(|(s, d)| on(s, &d, "This cannot be undone once committed."))
                .unwrap_or_default(),
        };
        self.pending.replace(Some(action));
        window.set_confirm_title(title.into());
        window.set_confirm_subtitle(subtitle.into());
        let codes: Vec<bool> = reasons.iter().map(|r| is_statement(r)).collect();
        let reasons: Vec<SharedString> = reasons.iter().map(|r| r.as_str().into()).collect();
        window.set_confirm_bullets(codes.iter().filter(|c| !**c).count() > 1);
        window.set_confirm_codes(ModelRc::new(VecModel::from(codes)));
        window.set_confirm_reasons(ModelRc::new(VecModel::from(reasons)));
        window.set_confirm_accept_label(accept.into());
        window.set_confirm_open(true);
    }

    pub(super) fn confirm(&self, window: &AppWindow, accepted: bool) {
        window.set_confirm_open(false);
        let Some(action) = self.pending.take() else {
            return;
        };
        if !accepted {
            return;
        }
        match action {
            Pending::Run(kind, statements) => self.run(window, kind, statements),
            Pending::SaveData => self.data_save_confirmed(window),
            Pending::SaveResult => self.result_save_confirmed(window),
            Pending::ApplyDesign => self.design_apply_confirmed(window),
            Pending::ApplySecurity => self.security_apply_confirmed(window),
            Pending::FinishPrepared(sql) => self.monitor_finish(window, sql),
            Pending::Destroy(node, sql) => self.object_destroy_confirmed(window, &node, &sql),
            Pending::Quit => self.quit_confirmed(window),
            Pending::Disconnect(id) => self.disconnect(window, id),
            Pending::Import => self.import_confirmed(window),
            Pending::CloseTab(id) => self.close_tab(window, id),
            Pending::DropVectorIndex(sql) => self.vectors_drop_confirmed(window, &sql),
            Pending::RemoveServer(id) => self.remove(window, id),
            Pending::RunScript(..) => self.script_confirm(window),
            Pending::Transfer => self.transfer_confirmed(window),
        }
    }

    /// Explain what Run would run: the selection or the statement at the caret.
    pub(super) fn explain_current(&self, window: &AppWindow, cursor: i32, anchor: i32) {
        let statements: Vec<String> = self
            .current_part(cursor, anchor)
            .into_iter()
            .map(|s| format!("EXPLAIN {s}"))
            .collect();
        self.run(window, RunKind::Explain, statements);
    }

    /// `LISTEN ch` / `UNLISTEN ch` run from the editor also drive the Notifications panel,
    /// whose own listener is what receives the messages.
    pub(super) fn follow_listen(&self, window: &AppWindow, report: &RunReport) {
        for statement in &report.statements {
            if !matches!(statement.outcome, StatementOutcome::Done { .. }) {
                continue;
            }
            let mut words = statement.sql.split_whitespace();
            let verb = words.next().unwrap_or_default().to_ascii_uppercase();
            let channel = words.next().unwrap_or_default().trim_end_matches(';');
            match verb.as_str() {
                "LISTEN" if !channel.is_empty() => self.notify_listen(window, channel),
                "UNLISTEN" if channel == "*" => {
                    let all = self.notify.borrow().channels.clone();
                    for name in all {
                        self.notify_unlisten(window, &name);
                    }
                },
                "UNLISTEN" if !channel.is_empty() => {
                    self.notify_unlisten(window, &channel.trim_matches('"').to_lowercase());
                },
                _ => {},
            }
        }
    }

    /// The status-bar numbers for a block selected in the Query (`data` false) or Data grid.
    pub(super) fn selection_summary(
        &self,
        window: &AppWindow,
        data: bool,
        (r1, c1, r2, c2): (i32, i32, i32, i32),
    ) {
        let set = if data {
            self.data_result.borrow().clone()
        } else {
            self.query_result
                .borrow()
                .as_ref()
                .map(|r| sorted(r, self.query_sort.get()))
        };
        let text = match (
            set,
            usize::try_from(r1),
            usize::try_from(c1),
            usize::try_from(r2),
            usize::try_from(c2),
        ) {
            (Some(set), Ok(r1), Ok(c1), Ok(r2), Ok(c2)) => crate::stats::summary(
                set.rows
                    .iter()
                    .skip(r1)
                    .take(r2.saturating_sub(r1) + 1)
                    .flat_map(|row| row.iter().skip(c1).take(c2.saturating_sub(c1) + 1))
                    .map(Option::as_deref),
            ),
            _ => String::new(),
        };
        window
            .global::<crate::ui::SelectionStore>()
            .set_summary(text.into());
    }

    /// Show result set `index` of the last run in the grid, JSON tab and status bar.
    pub(super) fn show_part(&self, window: &AppWindow, index: usize) {
        let Some(part) = self.parts.borrow().get(index).cloned() else {
            return;
        };
        self.part.set(index);
        window
            .global::<crate::ui::SelectionStore>()
            .set_summary(SharedString::new());
        let result = &part.result;
        self.query_result.replace(Some(result.clone()));
        self.query_sql.replace(Some(part.sql.clone()));
        self.query_sort.set(None);
        self.result_edit.replace(None);
        self.forget_history(Which::Query);
        window.set_cell_open(false);
        window.set_grid_selected_row(-1);
        window.set_grid_selected_col(-1);
        self.render_query_grid(window);
        self.result_shape_refresh(window);
        window.set_json_text(to_json(result).into());
        let n = result.rows.len();
        window.set_rows_note(
            if crate::driver::row_cap() > 0 && n >= crate::driver::row_cap() {
                format!(
                    "Showing the first {} rows. Add a LIMIT or a WHERE to see the rest.",
                    group_thousands(crate::driver::row_cap())
                )
            } else {
                String::new()
            }
            .into(),
        );
        window.set_status_rows(rows_label(n).into());
        window.set_result_summary(
            format!("{} · {}", rows_label(n), format_elapsed(part.elapsed)).into(),
        );
        self.chart_reset(window);
    }

    /// The result tabs under the editor; none when the run returned one result set or none.
    pub(super) fn publish_parts(&self, window: &AppWindow) {
        let parts = self.parts.borrow();
        let rows: Vec<ResultPart> = if parts.len() < 2 && !parts.iter().any(|p| p.pinned) {
            Vec::new()
        } else {
            parts
                .iter()
                .enumerate()
                .map(|(i, p)| ResultPart {
                    label: part_label(i, &p.sql, &parts).into(),
                    sql: first_line(&p.sql).into(),
                    rows: rows_label(p.result.rows.len()).into(),
                    pinned: p.pinned,
                })
                .collect()
        };
        window.set_result_parts(ModelRc::new(VecModel::from(rows)));
        window.set_result_part(i32::try_from(self.part.get()).unwrap_or(0));
    }

    /// Pin or unpin the result tab on show.
    pub(super) fn toggle_pin_part(&self, window: &AppWindow) {
        let index = self.part.get();
        let pinned = {
            let mut parts = self.parts.borrow_mut();
            let Some(part) = parts.get_mut(index) else {
                return;
            };
            part.pinned = !part.pinned;
            part.pinned
        };
        self.publish_parts(window);
        self.toast(
            window,
            if pinned {
                "Pinned: the next run opens its results beside this tab"
            } else {
                "Unpinned: the next run replaces this tab"
            },
            false,
        );
    }

    /// A result tab picked: refused while the showing one has unsaved edits.
    pub(super) fn pick_part(&self, window: &AppWindow, index: usize) {
        if index == self.part.get() || self.result_has_unsaved(window) {
            window.set_result_part(i32::try_from(self.part.get()).unwrap_or(0));
            return;
        }
        self.show_part(window, index);
        self.publish_parts(window);
        window.set_result_tab("results".into());
    }

    pub(super) fn finish_run(
        &self,
        window: &AppWindow,
        kind: RunKind,
        server: u32,
        database: &str,
        result: Result<RunReport, String>,
    ) {
        self.running.set(false);
        let report = match result {
            Ok(report) => report,
            Err(message) => {
                // The session could not be opened at all.
                window.set_messages(ModelRc::new(VecModel::from(vec![MessageRow {
                    ok: false,
                    title: message.into(),
                    detail: format!("while connecting to {database}").into(),
                    time: SharedString::new(),
                }])));
                window.set_has_error(true);
                window.set_result_tab("messages".into());
                self.publish_target(window);
                return;
            },
        };

        self.txn.set(report.txn);
        self.follow_listen(window, &report);
        let failure = report.failure().is_some();
        window.set_has_error(failure);
        // Point at the statement that failed: selected in the editor, or the exact spot when
        // the server says which line and column.
        if kind == RunKind::Script
            && let Some(failed) = report.failure()
            && let StatementOutcome::Failed { message, .. } = &failed.outcome
        {
            let spot = error_spot(&self.sql.borrow(), &failed.sql, message);
            if let Some((start, end)) = spot {
                self.move_caret(window, start, (end > start).then_some(end));
            }
        }
        // Commit and Rollback add their line under the run they close, rather than replacing
        // the messages of the result still shown above.
        let mut lines = if kind == RunKind::Txn {
            window.get_messages().iter().collect()
        } else {
            Vec::new()
        };
        lines.extend(messages(&report));
        window.set_messages(ModelRc::new(VecModel::from(lines)));
        window.set_status_timing(format_elapsed(report.elapsed()).into());

        match kind {
            RunKind::Script => {
                let parts: Vec<Part> = report
                    .statements
                    .iter()
                    .filter_map(|s| match &s.outcome {
                        StatementOutcome::Done { result, .. } if !result.columns.is_empty() => {
                            Some(Part {
                                sql: s.sql.clone(),
                                result: result.clone(),
                                elapsed: s.elapsed,
                                pinned: false,
                            })
                        },
                        _ => None,
                    })
                    .collect();
                let shown = !parts.is_empty();
                // Pinned result tabs stay, ahead of the new ones.
                let mut kept: Vec<Part> = self
                    .parts
                    .borrow()
                    .iter()
                    .filter(|p| p.pinned)
                    .cloned()
                    .collect();
                kept.extend(parts);
                let parts = kept;
                // The last result set shows first, as before; the others are a click away.
                let last = parts.len().saturating_sub(1);
                self.parts.replace(parts);
                self.part.set(last);
                if shown {
                    self.show_part(window, last);
                } else {
                    self.query_result.replace(None);
                    self.result_edit.replace(None);
                    self.result_shape_refresh(window);
                    window.set_cell_open(false);
                    window.set_grid_columns(ModelRc::new(VecModel::<GridColumn>::default()));
                    window.set_grid_rows(ModelRc::new(VecModel::<GridRow>::default()));
                    window.set_json_text(SharedString::new());
                    window.set_rows_note(SharedString::new());
                    window.set_status_rows(SharedString::new());
                    window.set_result_summary(
                        format!(
                            "{} statement{} · {}",
                            report.statements.len(),
                            if report.statements.len() == 1 {
                                ""
                            } else {
                                "s"
                            },
                            format_elapsed(report.elapsed())
                        )
                        .into(),
                    );
                }
                self.publish_parts(window);
                self.record_history(window, server, database, &report);
                window.set_result_tab(
                    if failure || !shown {
                        "messages"
                    } else {
                        "results"
                    }
                    .into(),
                );
                // A script that changed the schema makes the loaded catalog stale.
                if report.statements.iter().any(|s| changes_schema(&s.sql))
                    && self.tree.borrow().catalog(server, database).is_some()
                {
                    let id = Node::Database {
                        server,
                        database: database.to_owned(),
                    }
                    .id();
                    self.tree.borrow_mut().forget_catalog(server, database);
                    if self.tree.borrow().is_expanded(&id)
                        && let Some(fetch) = self.tree.borrow_mut().expand(&id)
                    {
                        self.dispatch(window, fetch);
                    }
                    self.publish(window);
                }
            },
            RunKind::Explain => {
                let mut steps = Vec::new();
                for statement in &report.statements {
                    if let StatementOutcome::Done { result, .. } = &statement.outcome {
                        let sql = statement
                            .sql
                            .strip_prefix("EXPLAIN ")
                            .unwrap_or(&statement.sql);
                        let lines: Vec<String> = result
                            .rows
                            .iter()
                            .map(|row| {
                                row.iter()
                                    .map(|v| v.as_deref().unwrap_or("NULL"))
                                    .collect::<Vec<_>>()
                                    .join("  ")
                            })
                            .collect();
                        steps.extend(plan_rows(first_line(sql), &lines));
                    }
                }
                window.set_plan_rows(ModelRc::new(VecModel::from(steps)));
                window.set_result_tab(if failure { "messages" } else { "plan" }.into());
            },
            RunKind::Txn => {
                if failure {
                    window.set_result_tab("messages".into());
                }
            },
        }
        self.publish_target(window);
    }

    pub(super) fn stop(&self) {
        if let Some(target) = self.current_target() {
            self.backend.cancel(&target);
        }
    }

    // ── Grid: ordering and cells ────────────────────────────────────────────

    /// Draw the Query grid from the kept result, in the user's chosen order.
    pub(super) fn render_query_grid(&self, window: &AppWindow) {
        let Some(result) = self.query_result.borrow().clone() else {
            return;
        };
        let sort = self.query_sort.get();
        let shown = sorted(&result, sort);
        let (mut columns, _, _) = grid(&shown, 0, sort, &self.widths(Which::Query));
        let width = self.hide_columns(window, Which::Query, &mut columns);
        window.set_grid_columns(ModelRc::new(VecModel::from(columns)));
        window.set_grid_columns_width(width);
        // Every row, made only as the grid scrolls to it.
        window.set_grid_rows(ModelRc::new(rows_model::ResultRows::new(shown)));
        window.set_cell_open(false);
        window.set_grid_selected_row(-1);
        window.set_grid_selected_col(-1);
        self.publish_result_edits(window);
    }

    /// Header click on the Query grid: ascending → descending → as returned. Sorting happens
    /// here on the rows already fetched, so it never re-runs a script that may have side effects.
    pub(super) fn grid_sort(&self, window: &AppWindow, column: usize) {
        // Staged edits are tied to the rows as they are ordered now.
        if self.result_has_unsaved(window) {
            return;
        }
        self.query_sort
            .set(next_sort(self.query_sort.get(), column));
        self.render_query_grid(window);
    }

    pub(super) fn grid_cell(&self, window: &AppWindow, row: usize, column: usize) {
        if let Some((name, kind, value, staged)) = self.query_value(row, column) {
            window.set_cell_column(name.into());
            window.set_cell_kind(kind.into());
            window.set_cell_null(value.is_none());
            let text: SharedString = value.unwrap_or_default().into();
            window.set_cell_value(text.clone());
            super::preview_binary(window, text.as_str());
            window.set_cell_draft(text);
            window.set_results_cell_staged(staged);
            window.set_cell_open(true);
        }
    }
}

/// Where `statement` (which failed with `message`) sits in the editor text `editor`, as a
/// byte range to select. When the message names a line and column (`Line: 1, Column: 8`), the
/// range is that one spot; otherwise it is the whole statement.
fn error_spot(editor: &str, statement: &str, message: &str) -> Option<(usize, usize)> {
    let start = editor.find(statement.trim())?;
    let end = start + statement.trim().len();
    let number_after = |key: &str| -> Option<usize> {
        let at = message.find(key)? + key.len();
        message[at..]
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok()
    };
    if let (Some(line), Some(col)) = (number_after("Line:"), number_after("Column:")) {
        let text = &editor[start..end];
        let mut offset = 0;
        for (i, l) in text.split('\n').enumerate() {
            if i + 1 == line {
                let byte = l
                    .char_indices()
                    .nth(col.saturating_sub(1))
                    .map_or(l.len(), |(b, _)| b);
                let word = l[byte..]
                    .char_indices()
                    .find(|(_, c)| !(c.is_alphanumeric() || *c == '_'))
                    .map_or(l.len() - byte, |(b, _)| b)
                    .max(1)
                    .min(l.len().saturating_sub(byte));
                let at = start + offset + byte;
                return Some((at, at + word));
            }
            offset += l.len() + 1;
        }
    }
    // "table not found: x", "column not found: y": the name it could not find.
    if let Some(at) = message.find("not found: ") {
        let name: String = message[at + 11..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
            .collect();
        if !name.is_empty()
            && let Some(rel) = editor[start..end].find(&name)
        {
            return Some((start + rel, start + rel + name.len()));
        }
    }
    Some((start, end))
}

impl Controller {
    /// The query tab's right-click menu: close this, the others, the
    /// ones to the right or all; rename; duplicate. A tab with unsaved work is never closed
    /// by a bulk close: it stays open and the toast says so.
    pub(super) fn tab_command(&self, window: &AppWindow, command: &str, id: u32) {
        let ids: Vec<u32> = self.tabs.borrow().iter().map(|t| t.id).collect();
        let Some(at) = ids.iter().position(|t| *t == id) else {
            return;
        };
        let closing: Vec<u32> = match command {
            "close" => {
                self.close_tab_checked(window, id);
                return;
            },
            "close-others" => ids.iter().copied().filter(|t| *t != id).collect(),
            "close-right" => ids[at + 1..].to_vec(),
            "close-all" => ids.clone(),
            "rename" => {
                let title = self.tabs.borrow()[at].title.clone();
                self.prompt_open(
                    window,
                    super::object_view::Prompt::RenameTab(id),
                    "Rename tab",
                    "Only the tab's name changes; a file it was opened from keeps its name.",
                    &title,
                    "",
                    "Rename",
                );
                return;
            },
            "duplicate" => {
                let (title, sql, target) = {
                    let tabs = self.tabs.borrow();
                    let tab = &tabs[at];
                    let sql = if id == self.active_tab.get() {
                        self.sql.borrow().clone()
                    } else {
                        tab.sql.clone()
                    };
                    (format!("{} copy", tab.title), sql, tab.target.clone())
                };
                self.new_tab(window, Some(&title), &sql);
                if let Some((server, database)) = target {
                    self.set_target(server, &database);
                }
                self.publish(window);
                return;
            },
            _ => return,
        };
        let mut kept = 0;
        for tab in closing {
            if self.tab_dirty(tab) || self.tab_result_edits(tab) > 0 {
                kept += 1;
            } else {
                self.close_tab(window, tab);
            }
        }
        if kept > 0 {
            self.toast(
                window,
                &format!(
                    "{kept} tab{} with unsaved changes stayed open.",
                    if kept == 1 { "" } else { "s" }
                ),
                false,
            );
        }
    }

    /// The tab's new name, from the rename dialog.
    pub(super) fn tab_rename(&self, window: &AppWindow, id: u32, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        if let Some(tab) = self.tabs.borrow_mut().iter_mut().find(|t| t.id == id) {
            title.clone_into(&mut tab.title);
        }
        self.publish_tabs(window);
    }
}

#[cfg(test)]
mod error_spot_tests {
    use super::error_spot;

    #[test]
    fn the_failed_statement_or_its_exact_word_is_selected() {
        let editor = "select 1;\nselect * from nosuch;";
        assert_eq!(
            error_spot(editor, "select * from nosuch", "table not found: nosuch"),
            Some((24, 30))
        );
        assert_eq!(
            error_spot(editor, "select * from nosuch", "permission denied"),
            Some((10, 30))
        );
        let editor = "select 1;\ncreate rule r;";
        let spot = error_spot(
            editor,
            "create rule r",
            "syntax error: Expected an object type after CREATE, found: rule at Line: 1, Column: 8",
        );
        assert_eq!(spot, Some((17, 21)));
        assert_eq!(&editor[17..21], "rule");
    }
}
