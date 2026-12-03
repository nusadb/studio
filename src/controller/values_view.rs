//! "Filter by values…" on a Data grid column: the column's distinct values
//! with their counts, ticked to build an `IN (…)` filter.

#[allow(clippy::wildcard_imports)]
use super::*;

/// Most distinct values offered; the list says when there are more.
const MOST: usize = 500;

#[derive(Debug, Clone, Default)]
pub(super) struct ValuePick {
    column: String,
    /// (value, rows with it, ticked); `None` is NULL.
    values: Vec<(Option<String>, String, bool)>,
    search: String,
    more: bool,
}

impl Controller {
    /// Read the distinct values of data column `c` (within the current filter).
    pub(super) fn values_open(&self, window: &AppWindow, c: usize) {
        let Some(state) = self.data.borrow().clone() else {
            return;
        };
        let Some(column) = Self::grid_models(window, grid_view::Which::Data)
            .0
            .row_data(c)
            .map(|col| col.name.to_string())
        else {
            return;
        };
        let Some(target) = self.target_for(state.server, &state.database) else {
            return;
        };
        let col = quote_ident(&column);
        let filter = state.filter.trim();
        let sql = format!(
            "SELECT {col}, count(*) FROM {}.{}{} GROUP BY {col} ORDER BY count(*) DESC, {col} LIMIT {}",
            quote_ident(&state.schema),
            quote_ident(&state.name),
            if filter.is_empty() {
                String::new()
            } else {
                format!(" WHERE {filter}")
            },
            MOST + 1
        );
        self.values.replace(Some(ValuePick {
            column: column.clone(),
            ..ValuePick::default()
        }));
        window.set_values_column(column.as_str().into());
        window.set_values_loading(true);
        window.set_values_open(true);
        self.values_publish(window);
        let weak = window.as_weak();
        self.backend.fetch_rows(
            target,
            sql,
            MOST + 1,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    w.set_values_loading(false);
                    match result {
                        Ok(rows) => {
                            if let Some(pick) = c.values.borrow_mut().as_mut() {
                                pick.more = rows.rows.len() > MOST;
                                pick.values = rows
                                    .rows
                                    .into_iter()
                                    .take(MOST)
                                    .map(|r| {
                                        let mut r = r.into_iter();
                                        let value = r.next().flatten();
                                        let count = r.next().flatten().unwrap_or_default();
                                        (value, count, false)
                                    })
                                    .collect();
                            }
                            c.values_publish(w);
                        },
                        Err(e) => {
                            w.set_values_open(false);
                            c.toast(w, &format!("Could not read the values: {e}"), true);
                        },
                    }
                });
            }),
        );
    }

    pub(super) fn values_search(&self, window: &AppWindow, text: &str) {
        if let Some(p) = self.values.borrow_mut().as_mut() {
            p.search = text.to_lowercase();
        }
        self.values_publish(window);
    }

    /// Tick or untick value `i` of the list as shown (after the search).
    pub(super) fn values_toggle(&self, window: &AppWindow, i: usize) {
        if let Some(p) = self.values.borrow_mut().as_mut() {
            let search = p.search.clone();
            if let Some(v) = p
                .values
                .iter_mut()
                .filter(|(v, _, _)| matches_search(v.as_ref(), &search))
                .nth(i)
            {
                v.2 = !v.2;
            }
        }
        self.values_publish(window);
    }

    /// Tick or untick every value shown.
    pub(super) fn values_all(&self, window: &AppWindow, on: bool) {
        if let Some(p) = self.values.borrow_mut().as_mut() {
            let search = p.search.clone();
            for v in p
                .values
                .iter_mut()
                .filter(|(v, _, _)| matches_search(v.as_ref(), &search))
            {
                v.2 = on;
            }
        }
        self.values_publish(window);
    }

    /// Apply: the ticked values become a filter, added to the one already there.
    pub(super) fn values_apply(&self, window: &AppWindow) {
        let Some(pick) = self.values.borrow_mut().take() else {
            return;
        };
        window.set_values_open(false);
        let Some(clause) = in_clause(&pick.column, &pick.values) else {
            return;
        };
        let current = self
            .data
            .borrow()
            .as_ref()
            .map(|d| d.filter.trim().to_owned())
            .unwrap_or_default();
        let filter = if current.is_empty() {
            clause
        } else {
            format!("({current}) AND {clause}")
        };
        window.set_data_filter(filter.as_str().into());
        self.data_filter(window, &filter);
    }

    pub(super) fn values_close(&self, window: &AppWindow) {
        self.values.replace(None);
        window.set_values_open(false);
    }

    fn values_publish(&self, window: &AppWindow) {
        let guard = self.values.borrow();
        let Some(p) = guard.as_ref() else {
            return;
        };
        let rows: Vec<ValueChoice> = p
            .values
            .iter()
            .filter(|(v, _, _)| matches_search(v.as_ref(), &p.search))
            .map(|(v, count, on)| ValueChoice {
                text: v.as_deref().unwrap_or("NULL").into(),
                null: v.is_none(),
                count: count.as_str().into(),
                on: *on,
            })
            .collect();
        let ticked = p.values.iter().filter(|v| v.2).count();
        window.set_values_note(
            if !p.search.is_empty() {
                format!(
                    "{} of {} values · {ticked} ticked",
                    rows.len(),
                    p.values.len()
                )
            } else if p.more {
                format!("The {MOST} most frequent values · {ticked} ticked")
            } else {
                format!("{} values · {ticked} ticked", p.values.len())
            }
            .into(),
        );
        window.set_values_ticked(i32::try_from(ticked).unwrap_or(0));
        window.set_values_items(ModelRc::new(VecModel::from(rows)));
    }
}

fn matches_search(value: Option<&String>, search: &str) -> bool {
    search.is_empty()
        || value
            .map_or("null", String::as_str)
            .to_lowercase()
            .contains(search)
}

/// `"col" IN ('a', 'b')`, with `OR "col" IS NULL` when NULL is ticked; `None` when nothing is.
fn in_clause(column: &str, values: &[(Option<String>, String, bool)]) -> Option<String> {
    let col = quote_ident(column);
    let picked: Vec<String> = values
        .iter()
        .filter(|v| v.2)
        .filter_map(|(v, _, _)| v.as_ref())
        .map(|v| format!("'{}'", v.replace('\'', "''")))
        .collect();
    let null = values.iter().any(|(v, _, on)| *on && v.is_none());
    match (picked.is_empty(), null) {
        (true, false) => None,
        (true, true) => Some(format!("{col} IS NULL")),
        (false, false) => Some(format!("{col} IN ({})", picked.join(", "))),
        (false, true) => Some(format!(
            "({col} IN ({}) OR {col} IS NULL)",
            picked.join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticked_values_make_an_in_filter() {
        let v = |s: Option<&str>, on: bool| (s.map(str::to_owned), "1".to_owned(), on);
        assert_eq!(in_clause("c", &[v(Some("a"), false)]), None);
        assert_eq!(
            in_clause("c", &[v(Some("a"), true), v(Some("o'k"), true)]).as_deref(),
            Some("\"c\" IN ('a', 'o''k')")
        );
        assert_eq!(
            in_clause("c", &[v(None, true)]).as_deref(),
            Some("\"c\" IS NULL")
        );
        assert_eq!(
            in_clause("c", &[v(Some("a"), true), v(None, true)]).as_deref(),
            Some("(\"c\" IN ('a') OR \"c\" IS NULL)")
        );
    }
}
