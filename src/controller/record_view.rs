//! A grid row shown as a form (Open record view), the jump along a foreign key to the row it
//! points at, and the date arithmetic behind the grid's date picker.

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::ui::RecordField;

impl Controller {
    /// Show row `row` of grid `which` as a form.
    pub(super) fn record_open(&self, window: &AppWindow, which: Which, row: usize) {
        let (columns, rows) = Self::grid_models(window, which);
        let count = rows.row_count();
        if row >= count || columns.row_count() == 0 {
            return;
        }
        self.record.set(Some((which, row)));
        let last = columns.row_count() - 1;
        let (names, kinds, values) = self.block(window, which, (row, 0, row, last));
        let fields: Vec<RecordField> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let value = values.first().and_then(|r| r.get(i).cloned()).flatten();
                RecordField {
                    name: name.as_str().into(),
                    null: value.is_none(),
                    value: value.unwrap_or_default().into(),
                    kind: kinds.get(i).cloned().unwrap_or_default().into(),
                }
            })
            .collect();
        let store = window.global::<crate::ui::RecordStore>();
        store.set_title(format!("Row {} of {count}", row + 1).into());
        store.set_fields(ModelRc::new(VecModel::from(fields)));
        store.set_has_prev(row > 0);
        store.set_has_next(row + 1 < count);
        store.set_open(true);
    }

    /// The next or previous row in the open record view.
    pub(super) fn record_step(&self, window: &AppWindow, by: i32) {
        let Some((which, row)) = self.record.get() else {
            return;
        };
        let Some(next) = row.checked_add_signed(by as isize) else {
            return;
        };
        self.record_open(window, which, next);
    }

    /// The open record as a JSON object, to the clipboard.
    pub(super) fn record_copy_json(&self, window: &AppWindow) {
        let fields = window.global::<crate::ui::RecordStore>().get_fields();
        let mut object = serde_json::Map::new();
        for f in fields.iter() {
            let value = if f.null {
                serde_json::Value::Null
            } else {
                crate::export::json_value(Some(f.value.to_string()), f.kind.as_str())
            };
            object.insert(f.name.to_string(), value);
        }
        let text =
            serde_json::to_string_pretty(&serde_json::Value::Object(object)).unwrap_or_default();
        window.invoke_copy_text(text.into());
        self.toast(window, "Copied the row as JSON", false);
    }

    /// Which columns of the Data screen's table are single-column foreign keys.
    pub(super) fn data_fk_flags(&self, columns: &[String]) -> Vec<bool> {
        let Some(node) = self.data_node() else {
            return Vec::new();
        };
        let info = self.info.borrow();
        let Some(Load::Ready(info)) = info.get(&node.id()) else {
            return Vec::new();
        };
        columns
            .iter()
            .map(|c| {
                info.constraints
                    .iter()
                    .any(|k| k.kind == "FOREIGN KEY" && k.columns.len() == 1 && k.columns[0] == *c)
            })
            .collect()
    }

    /// Open the row a foreign-key cell points at: the referenced table, filtered to it.
    pub(super) fn follow_fk(&self, window: &AppWindow, row: usize, col: usize) {
        let Some((column, _, value, _, _)) = self.data_value(row, col) else {
            return;
        };
        let Some(Node::Object {
            server,
            database,
            schema,
            ..
        }) = self.data_node()
        else {
            return;
        };
        let target = {
            let info = self.info.borrow();
            let Some(Load::Ready(info)) = self.data_node().and_then(|n| info.get(&n.id()).cloned())
            else {
                return;
            };
            info.constraints
                .iter()
                .find(|k| k.kind == "FOREIGN KEY" && k.columns.len() == 1 && k.columns[0] == column)
                .and_then(|k| k.references.clone())
        };
        let Some((table, ref_cols)) = target else {
            self.toast(
                window,
                &format!("{column} does not point at another table."),
                true,
            );
            return;
        };
        let Some(ref_col) = ref_cols.first() else {
            return;
        };
        let Some(value) = value else {
            self.toast(
                window,
                "This row points at nothing: the value is NULL.",
                false,
            );
            return;
        };
        let node = Node::Object {
            server,
            database,
            schema,
            name: table,
            kind: ObjectKind::Table,
        };
        self.open_data(window, &node);
        let filter = format!("{} = '{}'", quote_ident(ref_col), value.replace('\'', "''"));
        window.set_data_filter(filter.as_str().into());
        self.data_filter(window, &filter);
    }
}

/// Year (0), month (1) or day (2) of a date or timestamp text, or of today when it has none.
pub(super) fn date_part(text: &str, which: i32) -> i32 {
    let parts: Vec<i32> = text
        .get(..10)
        .unwrap_or_default()
        .split('-')
        .filter_map(|p| p.parse().ok())
        .collect();
    if parts.len() == 3 && (1..=12).contains(&parts[1]) && (1..=31).contains(&parts[2]) {
        return parts[usize::try_from(which).unwrap_or(0).min(2)];
    }
    let days = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() / 86_400),
    )
    .unwrap_or(0);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    match which {
        0 => i32::try_from(y).unwrap_or(2000),
        1 => i32::try_from(m).unwrap_or(1),
        _ => i32::try_from(d).unwrap_or(1),
    }
}

/// `text` with its date replaced; a timestamp keeps its time of day.
pub(super) fn with_date(text: &str, year: i32, month: i32, day: i32) -> String {
    let date = format!("{year:04}-{month:02}-{day:02}");
    match text.get(10..) {
        Some(rest)
            if text.get(..10).is_some_and(|d| d.matches('-').count() == 2) && !rest.is_empty() =>
        {
            format!("{date}{rest}")
        },
        _ => date,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_picker_reads_and_writes_dates_and_keeps_the_time() {
        assert_eq!(date_part("2025-07-01 09:45:00", 0), 2025);
        assert_eq!(date_part("2025-07-01", 1), 7);
        assert_eq!(date_part("2025-07-01", 2), 1);
        assert_eq!(
            with_date("2025-07-01 09:45:00", 2026, 1, 9),
            "2026-01-09 09:45:00"
        );
        assert_eq!(with_date("2025-07-01", 2026, 12, 31), "2026-12-31");
        assert_eq!(with_date("", 2026, 2, 3), "2026-02-03");
        assert!(date_part("", 0) >= 2026);
    }
}
