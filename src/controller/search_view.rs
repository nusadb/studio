//! The Search tab of the Data screen: full-text search over the open table's text columns,
//! ranked with `ts_rank`. The SQL comes from [`crate::fts`].

use std::collections::HashMap;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::{AppWindow, Controller, StatementOutcome, grid, on_ui};
use crate::backend::{ColumnDef, ResultSet};
use crate::fts::{self, Mode, Search};
use crate::profile::Family;
use crate::ui::{GridColumn, GridRow, SearchStore};

/// What the Search tab is set up for, and its last answer.
#[derive(Debug, Clone)]
pub(super) struct SearchState {
    id: String,
    server: u32,
    database: String,
    schema: String,
    table: String,
    columns: Vec<String>,
    /// Every column but vectors, shown with each match.
    shown: Vec<String>,
    last_sql: String,
    result: Option<ResultSet>,
}

/// Show why the search did not run, and no matches that belong to an earlier one.
fn fail(store: &SearchStore<'_>, message: impl Into<SharedString>) {
    store.set_error(message.into());
    store.set_summary(SharedString::new());
    store.set_result_columns(ModelRc::new(VecModel::<GridColumn>::default()));
    store.set_result_rows(ModelRc::new(VecModel::<GridRow>::default()));
}

/// The columns full-text search can read: text and character types, not uuids or addresses.
pub(super) fn search_columns(columns: &[ColumnDef]) -> Vec<String> {
    columns
        .iter()
        .filter(|c| {
            let t = c.data_type.to_ascii_lowercase();
            Family::of(&t) == Family::Text && !matches!(t.as_str(), "uuid" | "inet" | "cidr")
        })
        .map(|c| c.name.clone())
        .collect()
}

impl Controller {
    /// Set the tab up for the open table, keeping the choices when it is the same table.
    pub(super) fn search_load(&self, window: &AppWindow) {
        let Some((subject, columns, _)) = self.analysis_subject() else {
            return;
        };
        if self
            .search
            .borrow()
            .as_ref()
            .is_some_and(|s| s.id == subject.id)
        {
            return;
        }
        let text = search_columns(&columns);
        let store = window.global::<SearchStore>();
        store.set_columns(ModelRc::new(VecModel::from(
            text.iter()
                .map(|c| SharedString::from(c.as_str()))
                .collect::<Vec<_>>(),
        )));
        store.set_chosen(ModelRc::new(VecModel::from(vec![true; text.len()])));
        store.set_error(SharedString::new());
        store.set_summary(SharedString::new());
        store.set_has_sql(false);
        store.set_busy(false);
        store.set_result_columns(ModelRc::new(VecModel::<GridColumn>::default()));
        store.set_result_rows(ModelRc::new(VecModel::<GridRow>::default()));
        self.search.replace(Some(SearchState {
            id: subject.id.clone(),
            server: subject.server,
            database: subject.database.clone(),
            schema: subject.schema.clone(),
            table: subject.table.clone(),
            columns: text,
            shown: columns
                .iter()
                .filter(|c| Family::of(&c.data_type) != Family::Vector)
                .map(|c| c.name.clone())
                .collect(),
            last_sql: String::new(),
            result: None,
        }));
    }

    pub(super) fn search_toggle(&self, window: &AppWindow, i: i32) {
        let store = window.global::<SearchStore>();
        let mut chosen: Vec<bool> = slint::Model::iter(&store.get_chosen()).collect();
        if let Some(on) = usize::try_from(i).ok().and_then(|i| chosen.get_mut(i)) {
            *on = !*on;
        }
        store.set_chosen(ModelRc::new(VecModel::from(chosen)));
    }

    pub(super) fn search_run(&self, window: &AppWindow) {
        let Some(state) = self.search.borrow().clone() else {
            return;
        };
        let store = window.global::<SearchStore>();
        let chosen: Vec<bool> = slint::Model::iter(&store.get_chosen()).collect();
        let columns: Vec<String> = state
            .columns
            .iter()
            .zip(chosen)
            .filter(|(_, on)| *on)
            .map(|(c, _)| c.clone())
            .collect();
        let Ok(limit) = store.get_limit().trim().parse::<usize>() else {
            fail(&store, "Limit must be a whole number.");
            return;
        };
        let query = store.get_query().to_string();
        let filter = store.get_filter().to_string();
        let config = fts::CONFIGS
            .get(usize::try_from(store.get_config()).unwrap_or(0))
            .copied()
            .unwrap_or("simple");
        let search = Search {
            schema: &state.schema,
            table: &state.table,
            columns: &columns,
            shown: &state.shown,
            config,
            mode: Mode::at(usize::try_from(store.get_mode()).unwrap_or(0)),
            query: &query,
            filter: &filter,
            limit,
        };
        let (count, select) = match (search.count_sql(), search.select_sql()) {
            (Ok(c), Ok(s)) => (c, s),
            (Err(e), _) | (_, Err(e)) => {
                fail(&store, e);
                return;
            },
        };
        let Some(target) = self.target_for(state.server, &state.database) else {
            return;
        };
        if let Some(s) = self.search.borrow_mut().as_mut() {
            s.last_sql = format!("{select};\n");
        }
        store.set_has_sql(true);
        store.set_error(SharedString::new());
        store.set_busy(true);
        let weak = window.as_weak();
        let started = std::time::Instant::now();
        let id = state.id.clone();
        self.backend.run(
            target,
            vec![count, select],
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    let store = w.global::<SearchStore>();
                    store.set_busy(false);
                    // The tab moved on to another table meanwhile.
                    if c.search.borrow().as_ref().is_none_or(|s| s.id != id) {
                        return;
                    }
                    let report = match result {
                        Ok(r) => r,
                        Err(e) => {
                            fail(&store, e);
                            return;
                        },
                    };
                    let mut sets = Vec::new();
                    for s in &report.statements {
                        match &s.outcome {
                            StatementOutcome::Done { result, .. } => sets.push(result.clone()),
                            StatementOutcome::Failed { code, message } => {
                                fail(&store, super::explain(code.as_deref(), message));
                                return;
                            },
                        }
                    }
                    let [total, mut set] = <[ResultSet; 2]>::try_from(sets).unwrap_or_default();
                    let total: usize = total
                        .rows
                        .first()
                        .and_then(|r| r.first().cloned().flatten())
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(set.rows.len());
                    // Ranks to six decimals: enough to order by, short enough to read.
                    for row in &mut set.rows {
                        if let Some(Some(v)) = row.first_mut()
                            && let Ok(x) = v.parse::<f64>()
                        {
                            *v = crate::profile::round(&format!("{x:.6}"));
                        }
                    }
                    let (columns, width, rows) = grid(&set, set.rows.len(), None, &HashMap::new());
                    store.set_result_columns(ModelRc::new(VecModel::from(columns)));
                    store.set_result_width(width);
                    store.set_result_rows(ModelRc::new(VecModel::from(rows)));
                    let shown = set.rows.len();
                    let ms = started.elapsed().as_millis();
                    store.set_summary(
                        if total == 0 {
                            format!("No row matches · {ms} ms")
                        } else if shown < total {
                            format!(
                                "The best {shown} of {} matches · {ms} ms",
                                crate::backend::group_thousands(total)
                            )
                        } else {
                            format!(
                                "{total} match{} · {ms} ms",
                                if total == 1 { "" } else { "es" }
                            )
                        }
                        .into(),
                    );
                    if let Some(s) = c.search.borrow_mut().as_mut() {
                        s.result = Some(set);
                    }
                });
            }),
        );
    }

    pub(super) fn search_open_sql(&self, window: &AppWindow) {
        let Some(state) = self.search.borrow().clone() else {
            return;
        };
        if state.last_sql.is_empty() {
            return;
        }
        self.set_target(state.server, &state.database);
        self.new_tab(
            window,
            Some(&format!("search {}", state.table)),
            &state.last_sql,
        );
        window.set_screen("workspace".into());
        self.publish(window);
    }

    pub(super) fn search_copy(
        &self,
        window: &AppWindow,
        r1: i32,
        c1: i32,
        r2: i32,
        c2: i32,
        headers: bool,
    ) {
        let Some(set) = self.search.borrow().as_ref().and_then(|s| s.result.clone()) else {
            return;
        };
        let (Ok(r1), Ok(r2), Ok(c1), Ok(c2)) = (
            usize::try_from(r1.min(r2)),
            usize::try_from(r1.max(r2)),
            usize::try_from(c1.min(c2)),
            usize::try_from(c1.max(c2)),
        ) else {
            return;
        };
        let last = set.columns.len().saturating_sub(1);
        let cols: Vec<String> = set
            .columns
            .get(c1.min(last)..=c2.min(last))
            .map(<[String]>::to_vec)
            .unwrap_or_default();
        let rows: Vec<Vec<Option<String>>> = set
            .rows
            .iter()
            .skip(r1)
            .take(r2 - r1 + 1)
            .map(|r| r.iter().skip(c1).take(c2 - c1 + 1).cloned().collect())
            .collect();
        let text = if headers {
            crate::export::tsv(&cols, &rows)
        } else {
            rows.iter()
                .map(|r| {
                    r.iter()
                        .map(|v| v.clone().unwrap_or_default())
                        .collect::<Vec<_>>()
                        .join("\t")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        window.invoke_copy_text(text.into());
    }
}

#[cfg(test)]
mod tests {
    use super::search_columns;
    use crate::backend::ColumnDef;

    #[test]
    fn only_text_columns_are_searched() {
        let col = |name: &str, data_type: &str| ColumnDef {
            name: name.into(),
            data_type: data_type.into(),
            type_spec: data_type.into(),
            nullable: true,
            default: None,
            comment: None,
        };
        let cols = [
            col("id", "integer"),
            col("title", "text"),
            col("code", "character varying"),
            col("ref", "uuid"),
            col("embedding", "vector"),
        ];
        assert_eq!(search_columns(&cols), ["title", "code"]);
    }
}
