//! Copying rows, exporting results and the run history.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Controller {
    // ── Copy and export ─────────────────────────────────────────────────────

    /// Show a short notice in the corner.
    pub(super) fn toast(&self, window: &AppWindow, text: &str, error: bool) {
        window.set_toast_text(text.into());
        window.set_toast_error(error);
        self.toast_serial
            .set(self.toast_serial.get().wrapping_add(1));
        window.set_toast_serial(self.toast_serial.get());
    }

    pub(super) fn copy_rows(
        &self,
        window: &AppWindow,
        result: &ResultSet,
        rows: &[Vec<Option<String>>],
    ) {
        window.invoke_copy_text(export::tsv(&result.columns, rows).into());
        self.toast(
            window,
            &format!(
                "Copied {} with the header, separated by tabs and ready to paste into a spreadsheet",
                rows_label(rows.len())
            ),
            false,
        );
    }

    pub(super) fn copy_query_row(&self, window: &AppWindow) {
        let Some(result) = self.query_result.borrow().clone() else {
            return;
        };
        let shown = sorted(&result, self.query_sort.get());
        if let Ok(row) = usize::try_from(window.get_grid_selected_row())
            && let Some(values) = shown.rows.get(row)
        {
            self.copy_rows(window, &shown, std::slice::from_ref(values));
        }
    }

    pub(super) fn copy_query_all(&self, window: &AppWindow) {
        let Some(result) = self.query_result.borrow().clone() else {
            return;
        };
        let shown = sorted(&result, self.query_sort.get());
        self.copy_rows(window, &shown, &shown.rows);
    }

    pub(super) fn data_copy_row(&self, window: &AppWindow) {
        let Some(result) = self.data_result.borrow().clone() else {
            return;
        };
        if let Ok(row) = usize::try_from(window.get_data_selected_row())
            && let Some(values) = result.rows.get(row)
        {
            self.copy_rows(window, &result, std::slice::from_ref(values));
        }
    }

    /// Ask where to save an export. `None` when the user cancels.
    pub(super) fn choose_export_path(default_name: &str) -> Option<PathBuf> {
        // Debug builds can be driven without a desktop portal (automated UI checks).
        #[cfg(debug_assertions)]
        if let Some(dir) = std::env::var_os("NUSADB_STUDIO_EXPORT_DIR") {
            return Some(PathBuf::from(dir).join(default_name));
        }
        rfd::FileDialog::new()
            .set_title("Export rows")
            .set_file_name(default_name)
            .add_filter("CSV", &["csv"])
            .add_filter("Excel workbook", &["xlsx"])
            .add_filter("JSON", &["json"])
            .add_filter("SQL INSERT statements", &["sql"])
            .add_filter("JSON Lines (pandas, Spark)", &["jsonl"])
            .add_filter("TSV", &["tsv"])
            .add_filter("Markdown table", &["md"])
            .add_filter("Parquet (pandas, Spark)", &["parquet"])
            .save_file()
    }

    /// Stream `sql` on `target` into a file the user picks.
    pub(super) fn export_sql(
        &self,
        window: &AppWindow,
        target: Target,
        sql: String,
        default_name: &str,
    ) {
        let Some(path) = Self::choose_export_path(default_name) else {
            return;
        };
        let format = export::Format::from_path(&path);
        self.toast(window, &format!("Exporting to {}…", path.display()), false);
        let weak = window.as_weak();
        let shown = path.display().to_string();
        self.backend.export(
            target,
            sql,
            path,
            format,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| match result {
                    Ok(n) => c.toast(w, &format!("Exported {} to {shown}", rows_label(n)), false),
                    Err(message) => c.toast(w, &format!("Export failed: {message}"), true),
                });
            }),
        );
    }

    pub(super) fn export_query(&self, window: &AppWindow) {
        let Some(result) = self.query_result.borrow().clone() else {
            return;
        };
        let sql = self.query_sql.borrow().clone();
        // A read-only statement is run again and streamed, so the file holds every row rather
        // than the 1,000 the grid keeps. Anything that writes is never re-run: its fetched rows
        // are saved as they are.
        if let Some(sql) = sql
            && risk::assess(std::slice::from_ref(&sql), true).is_none()
            && let Some(target) = self.current_target()
        {
            self.export_sql(window, target, sql, "result.csv");
            return;
        }
        let Some(path) = Self::choose_export_path("result.csv") else {
            return;
        };
        let shown = sorted(&result, self.query_sort.get());
        let bytes = export::to_bytes(
            export::Format::from_path(&path),
            &shown.columns,
            &shown.types,
            &shown.rows,
            export::table_from_path(&path),
        );
        match std::fs::write(&path, bytes) {
            Ok(()) => self.toast(
                window,
                &format!(
                    "Exported {} to {}",
                    rows_label(shown.rows.len()),
                    path.display()
                ),
                false,
            ),
            Err(e) => self.toast(window, &format!("Export failed: {e}"), true),
        }
    }

    pub(super) fn data_export(&self, window: &AppWindow) {
        let Some(state) = self.data.borrow().clone() else {
            return;
        };
        let Some(target) = self.target_for(state.server, &state.database) else {
            return;
        };
        let filter = state.filter.trim();
        let sql = format!(
            "SELECT * FROM {}.{}{}{}",
            quote_ident(&state.schema),
            quote_ident(&state.name),
            if filter.is_empty() {
                String::new()
            } else {
                format!(" WHERE {filter}")
            },
            state
                .sort
                .as_ref()
                .map_or_else(String::new, |(column, desc)| format!(
                    " ORDER BY {}{}",
                    quote_ident(column),
                    if *desc { " DESC" } else { "" }
                ))
        );
        self.export_sql(window, target, sql, &format!("{}.csv", state.name));
    }

    // ── History ─────────────────────────────────────────────────────────────

    pub(super) fn record_history(
        &self,
        window: &AppWindow,
        server: u32,
        database: &str,
        report: &RunReport,
    ) {
        let server_name = self
            .store
            .borrow()
            .get(server)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let summary = match (report.failure(), report.last_result()) {
            (Some(failed), _) => match &failed.outcome {
                StatementOutcome::Failed { message, .. } => format!("failed: {message}"),
                StatementOutcome::Done { .. } => String::new(),
            },
            (None, Some(result)) => rows_label(result.rows.len()),
            (None, None) => format!(
                "{} statement{}",
                report.statements.len(),
                if report.statements.len() == 1 {
                    ""
                } else {
                    "s"
                }
            ),
        };
        let entry = HistoryEntry {
            sql: self.sql.borrow().trim().to_owned(),
            target: format!("{server_name} / {database}"),
            when: unix_now(),
            ok: report.failure().is_none(),
            summary,
        };
        {
            let mut history = self.history.borrow_mut();
            // Running the same script again moves it to the top instead of repeating it.
            history.retain(|h| !(h.sql == entry.sql && h.target == entry.target));
            history.insert(0, entry);
            history.truncate(self.history_limit.get());
        }
        if let Some(path) = &self.history_path {
            let _ = save_history(path, &self.history.borrow());
        }
        self.publish_history(window);
    }

    pub(super) fn publish_history(&self, window: &AppWindow) {
        let now = unix_now();
        let rows: Vec<HistoryRow> = self
            .history
            .borrow()
            .iter()
            .map(|h| HistoryRow {
                title: first_line(&h.sql).into(),
                meta: format!("{} · {} · {}", h.target, ago(now, h.when), h.summary).into(),
                ok: h.ok,
            })
            .collect();
        window.set_history(ModelRc::new(VecModel::from(rows)));
    }

    pub(super) fn pick_history(&self, window: &AppWindow, index: usize) {
        let sql = self.history.borrow().get(index).map(|h| h.sql.clone());
        if let Some(sql) = sql {
            self.replace_sql(window, &format!("{sql}\n"));
        }
    }
}
