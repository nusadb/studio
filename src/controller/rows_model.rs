//! The Query grid's rows as a lazy model: a row's cells are made only when the grid draws it,
//! so a result of a million rows costs no more to show than one of a hundred. Staged edits
//! sit in an overlay on top of the fetched values.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;

use slint::{Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use crate::backend::ResultSet;
use crate::ui::{GridCell, GridRow};

pub(super) struct ResultRows {
    shown: ResultSet,
    vectors: Vec<bool>,
    /// Cells that differ from the fetched value (staged edits).
    overlay: RefCell<HashMap<(usize, usize), GridCell>>,
    notify: ModelNotify,
}

impl ResultRows {
    pub(super) fn new(shown: ResultSet) -> Self {
        let vectors = shown.types.iter().map(|t| t == "vector").collect();
        Self {
            shown,
            vectors,
            overlay: RefCell::new(HashMap::new()),
            notify: ModelNotify::default(),
        }
    }

    /// The cell as fetched: one line, vectors cut short.
    fn fetched(&self, r: usize, c: usize) -> GridCell {
        let value = self
            .shown
            .rows
            .get(r)
            .and_then(|row| row.get(c))
            .cloned()
            .flatten();
        let vector = self.vectors.get(c).copied().unwrap_or(false);
        GridCell {
            text: match value.as_deref() {
                Some(v) if vector => crate::vector::compact(v).into(),
                // One line per cell; a newline inside a value would break the row.
                Some(v) => v.replace(['\n', '\r'], " ").into(),
                None => SharedString::new(),
            },
            null: value.is_none(),
            state: SharedString::new(),
            // A cut-short vector or a value with line breaks is edited in the value panel.
            long: value.as_deref().is_some_and(|v| {
                v.contains(['\n', '\r']) || (vector && crate::vector::compact(v) != v)
            }),
        }
    }

    /// Replace the staged cells; rows whose look changes are redrawn.
    pub(super) fn set_overlay(&self, next: HashMap<(usize, usize), GridCell>) {
        let mut rows: Vec<usize> = {
            let old = self.overlay.borrow();
            old.keys()
                .chain(next.keys())
                .filter(|k| old.get(k) != next.get(k))
                .map(|k| k.0)
                .collect()
        };
        rows.sort_unstable();
        rows.dedup();
        self.overlay.replace(next);
        for r in rows {
            self.notify.row_changed(r);
        }
    }
}

impl Model for ResultRows {
    type Data = GridRow;

    fn row_count(&self) -> usize {
        self.shown.rows.len()
    }

    fn row_data(&self, r: usize) -> Option<GridRow> {
        let row = self.shown.rows.get(r)?;
        let overlay = self.overlay.borrow();
        let cells: Vec<GridCell> = (0..row.len().max(self.shown.columns.len()))
            .map(|c| {
                overlay
                    .get(&(r, c))
                    .cloned()
                    .unwrap_or_else(|| self.fetched(r, c))
            })
            .collect();
        Some(GridRow {
            cells: ModelRc::new(VecModel::from(cells)),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
