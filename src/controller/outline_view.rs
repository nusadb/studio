//! The script outline (Ctrl+Shift+O): every statement of the editor, filtered by typing, a
//! pick moves the caret to it.

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::ui::OutlineRow;

impl Controller {
    pub(super) fn outline_open(&self, window: &AppWindow) {
        let entries: Vec<(usize, usize, String)> = {
            let sql = self.sql.borrow();
            crate::sql_split::outline(&sql)
                .into_iter()
                .map(|(at, text)| (at, sql[..at].matches('\n').count() + 1, text))
                .collect()
        };
        self.outline.replace(entries);
        self.outline_filter(window, "");
        window.set_outline_open(true);
    }

    pub(super) fn outline_filter(&self, window: &AppWindow, text: &str) {
        let needle = text.trim().to_lowercase();
        let all = self.outline.borrow();
        let shown: Vec<usize> = all
            .iter()
            .enumerate()
            .filter(|(_, (_, _, t))| needle.is_empty() || t.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
        let rows: Vec<OutlineRow> = shown
            .iter()
            .map(|&i| OutlineRow {
                line: all[i].1.to_string().into(),
                text: all[i].2.as_str().into(),
            })
            .collect();
        window.set_outline_note(
            if needle.is_empty() {
                format!(
                    "{} statement{}",
                    all.len(),
                    if all.len() == 1 { "" } else { "s" }
                )
            } else {
                format!("{} of {}", shown.len(), all.len())
            }
            .into(),
        );
        drop(all);
        self.outline_shown.replace(shown);
        window.set_outline_items(ModelRc::new(VecModel::from(rows)));
    }

    pub(super) fn outline_pick(&self, window: &AppWindow, index: usize) {
        let at = self
            .outline_shown
            .borrow()
            .get(index)
            .and_then(|&i| self.outline.borrow().get(i).map(|e| e.0));
        window.set_outline_open(false);
        if let Some(at) = at {
            window.global::<crate::ui::EditorFocus>().set_wanted(true);
            self.move_caret_with(window, at, None, true);
        }
    }
}
