//! The Compare screen: schema compare and data compare between two databases.

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::compare::{self, Change, DataDiff, Difference, Snapshot};
use crate::transfer;
use std::collections::HashSet;

/// The most rows read from each table for data compare.
const MAX_ROWS: usize = 200_000;

/// The most rows copied from one table by Transfer.
const TRANSFER_ROWS: usize = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Mode {
    #[default]
    Schema,
    Data,
    /// Copy tables (structure and rows) into another database.
    Transfer,
}

/// What the screen compares and what it found.
#[derive(Debug, Default)]
pub(super) struct CompareState {
    mode: Mode,
    /// Every `(server, database)` on offer, in the pickers' order.
    sides: Vec<(u32, String)>,
    source: Option<usize>,
    target: Option<usize>,
    snaps: HashMap<(u32, String), Load<Snapshot>>,
    /// The chosen schema, or table as `schema.table`, of each side.
    source_part: Option<String>,
    target_part: Option<String>,
    /// Compare once both snapshots, just asked for again, are in.
    pending: bool,
    key: String,
    /// Bumped on each compare, so a late reply from an older one is dropped.
    run: u64,
    running: bool,
    /// The rows read so far for data compare: source, target.
    fetched: (Option<ResultSet>, Option<ResultSet>),
    error: Option<String>,
    diffs: Vec<Difference>,
    data: Option<(DataDiff, String)>,
    chosen: Vec<bool>,
    /// A comparison finished since what is compared last changed.
    finished: bool,
    /// Transfer: the source tables, how each stands, and what happened.
    plan: Vec<transfer::Planned>,
    /// Per planned table: state ("new", "exists", "running", "done", "failed", "skipped")
    /// and what to say about it.
    moves: Vec<(&'static str, String)>,
    log: Vec<String>,
    moving: bool,
}

impl CompareState {
    fn side(&self, source: bool) -> Option<&(u32, String)> {
        self.sides
            .get(if source { self.source? } else { self.target? })
    }

    fn snap(&self, source: bool) -> Option<&Snapshot> {
        match self.snaps.get(self.side(source)?) {
            Some(Load::Ready(s)) => Some(s),
            _ => None,
        }
    }

    /// The choices under a database: its schemas, or its tables as `schema.table`.
    fn parts(&self, source: bool) -> Vec<String> {
        let Some(snap) = self.snap(source) else {
            return Vec::new();
        };
        match self.mode {
            Mode::Schema | Mode::Transfer => snap.schemas(),
            Mode::Data => snap
                .tables
                .iter()
                .map(|t| format!("{}.{}", t.schema, t.name))
                .collect(),
        }
    }

    fn part(&self, source: bool) -> Option<String> {
        if source {
            self.source_part.clone()
        } else {
            self.target_part.clone()
        }
    }

    fn set_part(&mut self, source: bool, part: Option<String>) {
        if source {
            self.source_part = part;
        } else {
            self.target_part = part;
        }
    }

    /// The default choice under a database: `public`, or the table the other side has.
    fn default_part(&self, source: bool) -> Option<String> {
        let parts = self.parts(source);
        if parts.is_empty() {
            return None;
        }
        let other = self.part(!source);
        let wanted = match (self.mode, &other) {
            (Mode::Data, Some(t)) => Some(t.clone()),
            (Mode::Schema | Mode::Transfer, Some(s)) => Some(s.clone()),
            _ => None,
        };
        let i = wanted
            .and_then(|w| parts.iter().position(|p| *p == w))
            .or_else(|| parts.iter().position(|p| p == "public"))
            .unwrap_or(0);
        parts.get(i).cloned()
    }

    fn table_key(&self) -> Vec<String> {
        let (Some(snap), Some(table)) = (self.snap(true), self.part(true)) else {
            return Vec::new();
        };
        let Some((schema, name)) = table.split_once('.') else {
            return Vec::new();
        };
        snap.tables
            .iter()
            .find(|t| t.schema == schema && t.name == name)
            .and_then(|t| t.primary_key.as_ref())
            .map(|k| k.columns.clone())
            .unwrap_or_default()
    }

    fn script(&self) -> Vec<String> {
        match &self.data {
            Some((diff, table)) => {
                let mut chosen = diff.clone();
                chosen.rows = diff
                    .rows
                    .iter()
                    .zip(&self.chosen)
                    .filter(|(_, on)| **on)
                    .map(|(r, _)| r.clone())
                    .collect();
                compare::sync_script(table, &chosen)
            },
            None => compare::script(
                self.diffs
                    .iter()
                    .zip(&self.chosen)
                    .filter(|(_, on)| **on)
                    .map(|(d, _)| d),
            ),
        }
    }
}

fn change_tag(change: Change) -> &'static str {
    match change {
        Change::Missing => "missing",
        Change::Extra => "extra",
        Change::Different => "different",
    }
}

fn shown(v: Option<&String>) -> String {
    v.map_or_else(
        || "NULL".to_owned(),
        |s| {
            let one = s.replace('\n', "↵");
            if one.chars().count() > 40 {
                format!("{}…", one.chars().take(39).collect::<String>())
            } else {
                one
            }
        },
    )
}

impl Controller {
    /// The rail opened the screen: offer every connected database.
    pub(super) fn compare_follow(&self, window: &AppWindow) {
        if window.get_screen() != "compare" {
            return;
        }
        let sides: Vec<(u32, String)> = {
            let store = self.store.borrow();
            let tree = self.tree.borrow();
            store
                .all()
                .flat_map(|p| match tree.databases(p.id) {
                    Some(list) => list.iter().map(|d| (p.id, d.clone())).collect::<Vec<_>>(),
                    None => Vec::new(),
                })
                .collect()
        };
        {
            let mut guard = self.compare.borrow_mut();
            let s = &mut *guard;
            // Keep the choices that are still on offer.
            let keep = |i: Option<usize>, old: &[(u32, String)]| {
                i.and_then(|i| old.get(i))
                    .and_then(|side| sides.iter().position(|x| x == side))
            };
            let (source, target) = (keep(s.source, &s.sides), keep(s.target, &s.sides));
            s.sides.clone_from(&sides);
            s.source = source;
            s.target = target;
            // A first visit starts on the database the navigator is on.
            if s.source.is_none()
                && let Some(node) = self.selection.borrow().as_ref()
                && let Some(db) = node.database()
            {
                s.source = sides
                    .iter()
                    .position(|(id, d)| *id == node.server() && d == db);
            }
        }
        for source in [true, false] {
            self.compare_load(window, source);
        }
        self.compare_publish(window);
    }

    /// "Compare with…" on a database: it becomes the source; the target is left to pick.
    pub(super) fn compare_from(&self, window: &AppWindow, server: u32, database: &str) {
        window.set_screen("compare".into());
        self.compare_follow(window);
        {
            let mut s = self.compare.borrow_mut();
            let side = (server, database.to_owned());
            s.source = s.sides.iter().position(|x| *x == side);
            s.source_part = None;
            let p = s.default_part(true);
            s.set_part(true, p);
            if s.target == s.source {
                s.target = None;
                s.target_part = None;
            }
            Self::compare_clear(&mut s);
        }
        self.compare_load(window, true);
        self.compare_publish(window);
    }

    /// Read the snapshot of one side, unless it is held already.
    fn compare_load(&self, window: &AppWindow, source: bool) {
        let side = {
            let s = self.compare.borrow();
            match s.side(source) {
                Some(side) if !s.snaps.contains_key(side) => side.clone(),
                _ => return,
            }
        };
        let Some(target) = self.target_for(side.0, &side.1) else {
            return;
        };
        self.compare
            .borrow_mut()
            .snaps
            .insert(side.clone(), Load::Loading);
        let weak = window.as_weak();
        self.backend.snapshot(
            target,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    {
                        let mut s = c.compare.borrow_mut();
                        s.snaps.insert(
                            side.clone(),
                            match result {
                                Ok(snap) => Load::Ready(snap),
                                Err(e) => Load::Failed(e),
                            },
                        );
                        for source in [true, false] {
                            // A choice the database no longer has falls back to the default.
                            let gone = s.part(source).is_none_or(|p| !s.parts(source).contains(&p));
                            if s.side(source) == Some(&side) && gone {
                                let p = s.default_part(source);
                                s.set_part(source, p);
                            }
                        }
                        if s.mode == Mode::Data && s.key.is_empty() {
                            s.key = s.table_key().join(", ");
                        }
                    }
                    let ready = {
                        let s = c.compare.borrow();
                        s.pending && s.snap(true).is_some() && s.snap(false).is_some()
                    };
                    let failed = {
                        let s = c.compare.borrow();
                        s.pending
                            && [true, false].iter().any(|src| {
                                s.side(*src)
                                    .and_then(|x| s.snaps.get(x))
                                    .is_some_and(|l| matches!(l, Load::Failed(_)))
                            })
                    };
                    if ready {
                        c.compare.borrow_mut().pending = false;
                        if c.compare.borrow().mode == Mode::Transfer {
                            c.transfer_plan(w);
                        } else {
                            c.compare_schemas(w);
                        }
                    } else {
                        if failed {
                            let mut s = c.compare.borrow_mut();
                            s.pending = false;
                            s.running = false;
                        }
                        c.compare_publish(w);
                    }
                });
            }),
        );
    }

    pub(super) fn compare_mode(&self, window: &AppWindow, mode: &str) {
        {
            let mut s = self.compare.borrow_mut();
            if s.moving {
                return;
            }
            s.mode = match mode {
                "data" => Mode::Data,
                "transfer" => Mode::Transfer,
                _ => Mode::Schema,
            };
            s.source_part = None;
            s.target_part = None;
            s.source_part = s.default_part(true);
            s.target_part = s.default_part(false);
            s.key = if s.mode == Mode::Data {
                s.table_key().join(", ")
            } else {
                String::new()
            };
            Self::compare_clear(&mut s);
        }
        self.compare_publish(window);
    }

    fn compare_clear(s: &mut CompareState) {
        s.run += 1;
        s.running = false;
        s.error = None;
        s.diffs.clear();
        s.data = None;
        s.chosen.clear();
        s.fetched = (None, None);
        s.finished = false;
        s.pending = false;
        s.plan.clear();
        s.moves.clear();
        s.log.clear();
        s.moving = false;
    }

    pub(super) fn compare_side(&self, window: &AppWindow, source: bool, index: i32) {
        {
            let mut s = self.compare.borrow_mut();
            let i = usize::try_from(index).ok().filter(|i| *i < s.sides.len());
            if source {
                s.source = i;
                s.source_part = None;
            } else {
                s.target = i;
                s.target_part = None;
            }
            let p = s.default_part(source);
            s.set_part(source, p);
            if source && s.mode == Mode::Data {
                s.key = s.table_key().join(", ");
            }
            Self::compare_clear(&mut s);
        }
        self.compare_load(window, source);
        self.compare_publish(window);
    }

    pub(super) fn compare_part(&self, window: &AppWindow, source: bool, index: i32) {
        {
            let mut s = self.compare.borrow_mut();
            let picked = usize::try_from(index)
                .ok()
                .and_then(|i| s.parts(source).get(i).cloned());
            s.set_part(source, picked);
            if source && s.mode == Mode::Data {
                s.key = s.table_key().join(", ");
                // The same table on the other side, when it has one.
                if let Some(t) = s.part(true)
                    && s.parts(false).contains(&t)
                {
                    s.target_part = Some(t);
                }
            }
            Self::compare_clear(&mut s);
        }
        self.compare_publish(window);
    }

    pub(super) fn compare_key(&self, key: &str) {
        self.compare.borrow_mut().key = key.to_owned();
    }

    pub(super) fn compare_swap(&self, window: &AppWindow) {
        {
            let mut s = self.compare.borrow_mut();
            let s = &mut *s;
            std::mem::swap(&mut s.source, &mut s.target);
            std::mem::swap(&mut s.source_part, &mut s.target_part);
            Self::compare_clear(s);
        }
        self.compare_publish(window);
    }

    pub(super) fn compare_run(&self, window: &AppWindow) {
        let mode = self.compare.borrow().mode;
        match mode {
            // Both structures are read again, so a change made since shows.
            Mode::Schema | Mode::Transfer => {
                {
                    let mut s = self.compare.borrow_mut();
                    Self::compare_clear(&mut s);
                    for source in [true, false] {
                        if let Some(side) = s.side(source).cloned() {
                            s.snaps.remove(&side);
                        }
                    }
                    s.pending = true;
                    s.running = true;
                }
                self.compare_publish(window);
                for source in [true, false] {
                    self.compare_load(window, source);
                }
            },
            Mode::Data => self.compare_tables(window),
        }
    }

    fn compare_schemas(&self, window: &AppWindow) {
        {
            let mut s = self.compare.borrow_mut();
            Self::compare_clear(&mut s);
            let found = match (s.snap(true), s.part(true), s.snap(false), s.part(false)) {
                (Some(a), Some(from), Some(b), Some(to)) => Some(compare::diff(a, &from, b, &to)),
                _ => None,
            };
            match found {
                Some(diffs) => {
                    s.chosen = vec![true; diffs.len()];
                    s.diffs = diffs;
                    s.finished = true;
                },
                None => s.error = Some("Both sides need a database and a schema.".to_owned()),
            }
        }
        self.compare_publish(window);
    }

    fn compare_tables(&self, window: &AppWindow) {
        let (run, sides) = {
            let mut s = self.compare.borrow_mut();
            Self::compare_clear(&mut s);
            let key: Vec<String> = s
                .key
                .split(',')
                .map(|k| k.trim().to_owned())
                .filter(|k| !k.is_empty())
                .collect();
            let sides: Option<Vec<(Target, String)>> = [true, false]
                .into_iter()
                .map(|source| {
                    let (server, db) = s.side(source)?.clone();
                    let table = s.part(source)?;
                    let (schema, name) = table.split_once('.')?;
                    let order = if key.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " ORDER BY {}",
                            key.iter()
                                .map(|k| quote_ident(k))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    let sql = format!(
                        "SELECT * FROM {}.{}{order}",
                        quote_ident(schema),
                        quote_ident(name)
                    );
                    Some((self.target_for(server, &db)?, sql))
                })
                .collect();
            if key.is_empty() {
                s.error = Some(
                    "The table has no primary key; type the columns that identify a row."
                        .to_owned(),
                );
                (s.run, None)
            } else if sides.is_none() {
                s.error = Some("Both sides need a database and a table.".to_owned());
                (s.run, None)
            } else {
                s.running = true;
                (s.run, sides)
            }
        };
        self.compare_publish(window);
        let Some(sides) = sides else {
            return;
        };
        for (i, (target, sql)) in sides.into_iter().enumerate() {
            let weak = window.as_weak();
            self.backend.fetch_rows(
                target,
                sql,
                MAX_ROWS,
                Box::new(move |result| {
                    on_ui(&weak, move |c, w| c.compare_fetched(w, run, i == 0, result));
                }),
            );
        }
    }

    fn compare_fetched(
        &self,
        window: &AppWindow,
        run: u64,
        source: bool,
        result: Result<ResultSet, String>,
    ) {
        {
            let mut guard = self.compare.borrow_mut();
            let s = &mut *guard;
            if s.run != run || !s.running {
                return;
            }
            match result {
                Err(e) => {
                    s.running = false;
                    s.error = Some(format!(
                        "{} table: {e}",
                        if source { "Source" } else { "Target" }
                    ));
                },
                Ok(rows) => {
                    if source {
                        s.fetched.0 = Some(rows);
                    } else {
                        s.fetched.1 = Some(rows);
                    }
                },
            }
            if let (Some(a), Some(b)) = (&s.fetched.0, &s.fetched.1) {
                s.running = false;
                let key: Vec<String> = s
                    .key
                    .split(',')
                    .map(|k| k.trim().to_owned())
                    .filter(|k| !k.is_empty())
                    .collect();
                match compare::compare_rows(&a.columns, &a.rows, &b.columns, &b.rows, &key) {
                    Ok(diff) => {
                        let table = s
                            .part(false)
                            .and_then(|t| {
                                t.split_once('.')
                                    .map(|(x, y)| format!("{}.{}", quote_ident(x), quote_ident(y)))
                            })
                            .unwrap_or_default();
                        s.chosen = vec![true; diff.rows.len()];
                        s.data = Some((diff, table));
                        s.finished = true;
                    },
                    Err(e) => s.error = Some(e),
                }
                s.fetched = (None, None);
            }
        }
        self.compare_publish(window);
    }

    pub(super) fn compare_toggle(&self, window: &AppWindow, row: i32, on: bool) {
        if let Ok(row) = usize::try_from(row)
            && let Some(slot) = self.compare.borrow_mut().chosen.get_mut(row)
        {
            *slot = on;
        }
        self.compare_publish(window);
    }

    pub(super) fn compare_toggle_all(&self, window: &AppWindow, on: bool) {
        self.compare.borrow_mut().chosen.fill(on);
        self.compare_publish(window);
    }

    fn compare_script_text(&self) -> String {
        self.compare.borrow().script().join("\n")
    }

    pub(super) fn compare_copy(&self, window: &AppWindow) {
        let text = self.compare_script_text();
        if !text.is_empty() {
            window.invoke_copy_text(text.into());
            self.toast(window, "Copied the script", false);
        }
    }

    /// The script in a new editor tab on the target database, to review and run there.
    pub(super) fn compare_open(&self, window: &AppWindow) {
        let text = self.compare_script_text();
        let Some((server, database)) = self.compare.borrow().side(false).cloned() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let title = if self.compare.borrow().mode == Mode::Schema {
            "Schema sync"
        } else {
            "Data sync"
        };
        self.set_target(server, &database);
        self.new_tab(window, Some(title), &format!("{text}\n"));
        window.set_screen("workspace".into());
        self.publish(window);
    }

    fn compare_publish(&self, window: &AppWindow) {
        let s = self.compare.borrow();
        let label = |(server, db): &(u32, String)| -> SharedString {
            let name = self
                .store
                .borrow()
                .get(*server)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            format!("{name} / {db}").into()
        };
        let sides: Vec<SharedString> = s.sides.iter().map(label).collect();
        window.set_cmp_databases(ModelRc::new(VecModel::from(sides)));
        window.set_cmp_mode(
            match s.mode {
                Mode::Data => "data",
                Mode::Schema => "schema",
                Mode::Transfer => "transfer",
            }
            .into(),
        );
        window.set_cmp_moving(s.moving);
        let index = |i: Option<usize>| i.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1);
        let place = |source: bool| {
            let parts = s.parts(source);
            index(
                s.part(source)
                    .and_then(|p| parts.iter().position(|x| *x == p)),
            )
        };
        window.set_cmp_source(index(s.source));
        window.set_cmp_target(index(s.target));
        for source in [true, false] {
            let parts: Vec<SharedString> =
                s.parts(source).iter().map(|p| p.as_str().into()).collect();
            let loading = s
                .side(source)
                .and_then(|side| s.snaps.get(side))
                .is_some_and(|l| matches!(l, Load::Loading));
            let failed = s.side(source).and_then(|side| match s.snaps.get(side) {
                Some(Load::Failed(e)) => Some(e.clone()),
                _ => None,
            });
            if source {
                window.set_cmp_source_parts(ModelRc::new(VecModel::from(parts)));
                window.set_cmp_source_part(place(true));
                window.set_cmp_source_loading(loading);
            } else {
                window.set_cmp_target_parts(ModelRc::new(VecModel::from(parts)));
                window.set_cmp_target_part(place(false));
                window.set_cmp_target_loading(loading);
            }
            if let Some(e) = failed
                && s.error.is_none()
                && !s.running
            {
                window.set_cmp_state("error".into());
                window.set_cmp_error(
                    format!(
                        "Could not read the {}: {e}",
                        if source { "source" } else { "target" }
                    )
                    .into(),
                );
                window.set_cmp_key(s.key.as_str().into());
                return;
            }
        }
        window.set_cmp_key(s.key.as_str().into());

        let rows: Vec<CompareRow> = match &s.data {
            None if s.mode == Mode::Transfer => s
                .plan
                .iter()
                .zip(&s.moves)
                .zip(&s.chosen)
                .map(|((p, (state, detail)), on)| CompareRow {
                    change: (*state).into(),
                    kind: "table".into(),
                    object: p.name.as_str().into(),
                    detail: detail.as_str().into(),
                    on: *on,
                })
                .collect(),
            Some((diff, _)) => diff
                .rows
                .iter()
                .zip(&s.chosen)
                .map(|(r, on)| {
                    let key = diff
                        .key
                        .iter()
                        .zip(&r.key)
                        .map(|(k, v)| format!("{k} = {}", shown(v.as_ref())))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let detail = match r.change {
                        Change::Different => r
                            .cells
                            .iter()
                            .map(|(c, a, b)| {
                                format!("{c}: {} → {}", shown(b.as_ref()), shown(a.as_ref()))
                            })
                            .collect::<Vec<_>>()
                            .join("   "),
                        _ => r
                            .cells
                            .iter()
                            .filter(|(c, _, _)| !diff.key.contains(c))
                            .map(|(c, a, b)| format!("{c}: {}", shown(a.as_ref().or(b.as_ref()))))
                            .collect::<Vec<_>>()
                            .join("   "),
                    };
                    CompareRow {
                        change: change_tag(r.change).into(),
                        kind: "row".into(),
                        object: key.into(),
                        detail: detail.into(),
                        on: *on,
                    }
                })
                .collect(),
            None => s
                .diffs
                .iter()
                .zip(&s.chosen)
                .map(|(d, on)| CompareRow {
                    change: change_tag(d.change).into(),
                    kind: d.kind.into(),
                    object: d.object.as_str().into(),
                    detail: d.detail.as_str().into(),
                    on: *on,
                })
                .collect(),
        };
        let chosen = s.chosen.iter().filter(|on| **on).count();
        window.set_cmp_chosen(i32::try_from(chosen).unwrap_or(0));
        let count = |c: Change| match &s.data {
            Some((d, _)) => d.count(c),
            None => s.diffs.iter().filter(|d| d.change == c).count(),
        };
        let mut summary = vec![
            format!("{} only in source", count(Change::Missing)),
            format!("{} only in target", count(Change::Extra)),
            format!("{} different", count(Change::Different)),
        ];
        if let Some((d, _)) = &s.data {
            summary.push(format!("{} the same", group_thousands(d.same)));
            if !d.skipped.is_empty() {
                summary.push(format!("not compared: {}", d.skipped.join(", ")));
            }
        }
        if s.mode == Mode::Transfer {
            let new = s.plan.iter().filter(|p| !p.exists).count();
            summary = vec![
                format!("{} tables", s.plan.len()),
                format!("{new} not in the target yet"),
                format!("{} already there", s.plan.len() - new),
            ];
        }
        window.set_cmp_summary(summary.join(" · ").into());
        window.set_cmp_script(
            if s.mode == Mode::Transfer {
                s.log.join("\n")
            } else {
                s.script().join("\n")
            }
            .into(),
        );
        window.set_cmp_rows(ModelRc::new(VecModel::from(rows)));
        window.set_cmp_error(s.error.clone().unwrap_or_default().into());
        window.set_cmp_state(
            if s.running {
                "running"
            } else if s.error.is_some() {
                "error"
            } else if s.finished {
                "ready"
            } else {
                ""
            }
            .into(),
        );
    }

    // ── Transfer ────────────────────────────────────────────────────────────

    /// Both structures are in: list the source tables and how each stands in the target.
    fn transfer_plan(&self, window: &AppWindow) {
        {
            let mut s = self.compare.borrow_mut();
            Self::compare_clear(&mut s);
            let plan = match (s.snap(true), s.part(true), s.snap(false), s.part(false)) {
                (Some(a), Some(from), Some(b), Some(to)) => Some(transfer::plan(a, &from, b, &to)),
                _ => None,
            };
            match plan {
                Some(plan) => {
                    s.moves = plan
                        .iter()
                        .map(|p| match (p.exists, p.key.is_empty()) {
                            (true, _) if p.parent.is_some() => (
                                "exists",
                                format!(
                                    "a partition: its rows come with {}",
                                    p.parent.as_deref().unwrap_or_default()
                                ),
                            ),
                            (false, _) => (
                                "new",
                                "created in the target, then every row copied".to_owned(),
                            ),
                            (true, false) => (
                                "exists",
                                format!(
                                    "rows whose {} the target lacks are added",
                                    p.key.join(", ")
                                ),
                            ),
                            (true, true) => (
                                "exists",
                                "no primary key: copied only if the target table is empty"
                                    .to_owned(),
                            ),
                        })
                        .collect();
                    s.chosen = vec![true; plan.len()];
                    s.plan = plan;
                    s.finished = true;
                },
                None => s.error = Some("Both sides need a database and a schema.".to_owned()),
            }
        }
        self.compare_publish(window);
    }

    /// Transfer, asked from the screen: a production target is confirmed first.
    pub(super) fn transfer_start(&self, window: &AppWindow) {
        let (target, count, schema) = {
            let s = self.compare.borrow();
            (
                s.side(false).cloned(),
                s.chosen.iter().filter(|on| **on).count(),
                s.part(false).unwrap_or_default(),
            )
        };
        let Some((server, database)) = target else {
            return;
        };
        if count == 0 {
            return;
        }
        let production = self
            .store
            .borrow()
            .get(server)
            .is_some_and(|p| p.environment == Environment::Prod);
        if production {
            self.ask(
                window,
                Pending::Transfer,
                "Copy into a production database?",
                &[format!(
                    "{count} table{} into {database}.{schema}: missing tables are created and rows added",
                    if count == 1 { "" } else { "s" }
                )],
                "Copy to production",
            );
            return;
        }
        self.transfer_confirmed(window);
    }

    /// Create the missing tables in one transaction, then copy the rows table by table.
    pub(super) fn transfer_confirmed(&self, window: &AppWindow) {
        let (run, script, queue, target) = {
            let mut guard = self.compare.borrow_mut();
            let s = &mut *guard;
            let (Some(src), Some(from), Some(dst), Some(to), Some(side)) = (
                s.snap(true),
                s.part(true),
                s.snap(false),
                s.part(false),
                s.side(false).cloned(),
            ) else {
                return;
            };
            let chosen: Vec<transfer::Planned> = s
                .plan
                .iter()
                .zip(&s.chosen)
                .filter(|(_, on)| **on)
                .map(|(p, _)| p.clone())
                .collect();
            let new: Vec<String> = chosen
                .iter()
                .filter(|p| !p.exists)
                .map(|p| p.name.clone())
                .collect();
            let script = transfer::create_script(src, &from, dst, &to, &new);
            let queue = transfer::order(&chosen);
            s.run += 1;
            s.moving = true;
            s.log = vec![format!(
                "Copying {} table{} from {from} into {}.{to}",
                queue.len(),
                if queue.len() == 1 { "" } else { "s" },
                side.1
            )];
            for (p, m) in s.plan.iter().zip(s.moves.iter_mut()) {
                if queue.iter().any(|q| q.name == p.name) {
                    *m = ("running", "waiting".to_owned());
                }
            }
            (s.run, script, queue, self.target_for(side.0, &side.1))
        };
        self.compare_publish(window);
        let Some(target) = target else {
            return;
        };
        if script.is_empty() {
            self.transfer_copy(window, run, queue, 0, 0);
            return;
        }
        let count = script
            .iter()
            .filter(|s| s.starts_with("CREATE TABLE"))
            .count();
        let mut statements = vec!["BEGIN".to_owned()];
        statements.extend(script);
        statements.push("COMMIT".to_owned());
        let weak = window.as_weak();
        let rollback = target.clone();
        self.backend.run(
            target,
            statements,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    if c.compare.borrow().run != run {
                        return;
                    }
                    let failure = match &result {
                        Err(e) => Some(e.clone()),
                        Ok(report) => report.failure().map(|f| match &f.outcome {
                            StatementOutcome::Failed { message, .. } => {
                                format!("{message} (in: {})", first_line(&f.sql))
                            },
                            StatementOutcome::Done { .. } => String::new(),
                        }),
                    };
                    if let Some(message) = failure {
                        c.backend
                            .run(rollback, vec!["ROLLBACK".to_owned()], Box::new(|_| {}));
                        {
                            let mut s = c.compare.borrow_mut();
                            s.moving = false;
                            s.log.push(format!(
                                "Creating the tables failed, nothing was copied: {message}"
                            ));
                            for m in &mut s.moves {
                                if m.0 == "running" {
                                    *m = (
                                        "failed",
                                        "not copied: the tables could not be created".to_owned(),
                                    );
                                }
                            }
                        }
                        c.compare_publish(w);
                        return;
                    }
                    c.compare.borrow_mut().log.push(format!(
                        "Created {count} table{} with their keys, indexes and foreign keys",
                        if count == 1 { "" } else { "s" }
                    ));
                    c.transfer_after_create(w);
                    c.transfer_copy(w, run, queue, 0, 0);
                });
            }),
        );
    }

    /// The target's structure changed: its navigator catalog is read again when shown.
    fn transfer_after_create(&self, window: &AppWindow) {
        let side = self.compare.borrow().side(false).cloned();
        if let Some((server, database)) = side {
            self.tree.borrow_mut().forget_catalog(server, &database);
            self.publish(window);
        }
    }

    fn transfer_mark(&self, name: &str, state: &'static str, detail: String) {
        let mut guard = self.compare.borrow_mut();
        let s = &mut *guard;
        if let Some(i) = s.plan.iter().position(|p| p.name == name)
            && let Some(m) = s.moves.get_mut(i)
        {
            *m = (state, detail);
        }
    }

    /// Copy the rows of `queue[i]`, then go on with the next table.
    fn transfer_copy(
        &self,
        window: &AppWindow,
        run: u64,
        queue: Vec<transfer::Planned>,
        i: usize,
        copied: usize,
    ) {
        let Some(table) = queue.get(i).cloned() else {
            {
                let mut s = self.compare.borrow_mut();
                s.moving = false;
                // Only the tables of this run: an unticked one may still show an older failure.
                let failed = s
                    .plan
                    .iter()
                    .zip(&s.moves)
                    .filter(|(p, m)| m.0 == "failed" && queue.iter().any(|q| q.name == p.name))
                    .count();
                s.log.push(format!(
                    "Done: {} row{} copied{}",
                    group_thousands(copied),
                    if copied == 1 { "" } else { "s" },
                    if failed > 0 {
                        format!(
                            ", {failed} table{} failed",
                            if failed == 1 { "" } else { "s" }
                        )
                    } else {
                        String::new()
                    }
                ));
            }
            self.compare_publish(window);
            self.toast(window, "Transfer finished", false);
            return;
        };
        let (sides, from, to) = {
            let s = self.compare.borrow();
            let sides = s.side(true).cloned().zip(s.side(false).cloned());
            (
                sides,
                s.part(true).unwrap_or_default(),
                s.part(false).unwrap_or_default(),
            )
        };
        let Some(((ss, sd), (ts, td))) = sides else {
            return;
        };
        let (Some(source), Some(target)) = (self.target_for(ss, &sd), self.target_for(ts, &td))
        else {
            return;
        };
        // Reading the parent reads its partitions' rows, and inserting there routes them back.
        if let Some(parent) = table
            .parent
            .as_ref()
            .filter(|p| queue.iter().any(|q| &q.name == *p))
        {
            self.transfer_mark(
                &table.name,
                "skipped",
                format!("its rows come through the parent {parent}"),
            );
            self.transfer_copy(window, run, queue, i + 1, copied);
            return;
        }
        self.transfer_mark(&table.name, "running", "reading the rows".to_owned());
        self.compare_publish(window);
        let from_table = format!("{}.{}", quote_ident(&from), quote_ident(&table.name));
        let to_table = format!("{}.{}", quote_ident(&to), quote_ident(&table.name));
        let weak = window.as_weak();
        self.backend.fetch_rows(
            source,
            format!("SELECT * FROM {from_table}"),
            // One more than the limit, to tell a table of exactly that size from a bigger one.
            TRANSFER_ROWS + 1,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    if c.compare.borrow().run != run {
                        return;
                    }
                    let rows = match result {
                        Ok(rows) => rows,
                        Err(e) => {
                            c.transfer_mark(&table.name, "failed", format!("reading failed: {e}"));
                            c.transfer_copy(w, run, queue, i + 1, copied);
                            return;
                        },
                    };
                    // What the target holds already: its keys, or (with no key) whether it
                    // has any row at all.
                    let probe = if !table.exists {
                        None
                    } else if table.key.is_empty() {
                        Some(format!("SELECT * FROM {to_table} LIMIT 1"))
                    } else {
                        Some(format!(
                            "SELECT {} FROM {to_table}",
                            table.key.iter().map(|k| quote_ident(k)).collect::<Vec<_>>().join(", ")
                        ))
                    };
                    match probe {
                        None => c.transfer_write(w, run, queue, i, copied, rows, &HashSet::new()),
                        Some(sql) => {
                            let weak = w.as_weak();
                            c.backend.fetch_rows(
                                target,
                                sql,
                                usize::MAX,
                                Box::new(move |there| {
                                    on_ui(&weak, move |c, w| {
                                        if c.compare.borrow().run != run {
                                            return;
                                        }
                                        match there {
                                            Err(e) => {
                                                c.transfer_mark(
                                                    &table.name,
                                                    "failed",
                                                    format!("reading the target failed: {e}"),
                                                );
                                                c.transfer_copy(w, run, queue, i + 1, copied);
                                            },
                                            Ok(there) if table.key.is_empty() => {
                                                if there.rows.is_empty() {
                                                    c.transfer_write(w, run, queue, i, copied, rows, &HashSet::new());
                                                } else {
                                                    c.transfer_mark(
                                                        &table.name,
                                                        "skipped",
                                                        "skipped: no primary key and the target table has rows".to_owned(),
                                                    );
                                                    c.transfer_copy(w, run, queue, i + 1, copied);
                                                }
                                            },
                                            Ok(there) => {
                                                let have = transfer::keys_of(&there.columns, &there.rows, &table.key);
                                                c.transfer_write(w, run, queue, i, copied, rows, &have);
                                            },
                                        }
                                    });
                                }),
                            );
                        },
                    }
                });
            }),
        );
    }

    /// Insert the rows the target lacks, in one transaction, then the next table.
    #[allow(clippy::too_many_arguments)]
    fn transfer_write(
        &self,
        window: &AppWindow,
        run: u64,
        queue: Vec<transfer::Planned>,
        i: usize,
        copied: usize,
        rows: ResultSet,
        have: &HashSet<Vec<Option<String>>>,
    ) {
        let Some(table) = queue.get(i).cloned() else {
            return;
        };
        let to = self.compare.borrow().part(false).unwrap_or_default();
        let to_table = format!("{}.{}", quote_ident(&to), quote_ident(&table.name));
        let mut rows = rows;
        let capped = rows.rows.len() > TRANSFER_ROWS;
        rows.rows.truncate(TRANSFER_ROWS);
        // Into a table that was already there, only the columns both sides have, by name.
        let shared: Option<Vec<String>> = table.exists.then(|| {
            let s = self.compare.borrow();
            s.snap(false)
                .and_then(|snap| {
                    snap.tables
                        .iter()
                        .find(|t| t.schema == to && t.name == table.name)
                })
                .map(|t| {
                    rows.columns
                        .iter()
                        .filter(|c| t.columns.iter().any(|x| x.name == **c))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        });
        let (columns, data) = match &shared {
            Some(cols) if cols.len() < rows.columns.len() => {
                let at: Vec<usize> = cols
                    .iter()
                    .filter_map(|c| rows.columns.iter().position(|x| x == c))
                    .collect();
                let data: Vec<Vec<Option<String>>> = rows
                    .rows
                    .iter()
                    .map(|r| at.iter().map(|i| r.get(*i).cloned().flatten()).collect())
                    .collect();
                (cols.clone(), data)
            },
            _ => (rows.columns.clone(), rows.rows.clone()),
        };
        if columns.is_empty() {
            self.transfer_mark(
                &table.name,
                "skipped",
                "skipped: the target table has none of its columns".to_owned(),
            );
            self.transfer_copy(window, run, queue, i + 1, copied);
            return;
        }
        let left_out = rows.columns.len() - columns.len();
        let (statements, n) = transfer::inserts(&to_table, &columns, &data, &table.key, have);
        if n == 0 {
            self.transfer_mark(
                &table.name,
                "same",
                "nothing to add: the target has every row".to_owned(),
            );
            self.transfer_copy(window, run, queue, i + 1, copied);
            return;
        }
        let Some(target) = self
            .compare
            .borrow()
            .side(false)
            .cloned()
            .and_then(|(s, d)| self.target_for(s, &d))
        else {
            return;
        };
        self.transfer_mark(
            &table.name,
            "running",
            format!("adding {} rows", group_thousands(n)),
        );
        self.compare_publish(window);
        let mut script = vec!["BEGIN".to_owned()];
        script.extend(statements);
        script.push("COMMIT".to_owned());
        let rollback = target.clone();
        let weak = window.as_weak();
        self.backend.run(
            target,
            script,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    if c.compare.borrow().run != run {
                        return;
                    }
                    let failure = match &result {
                        Err(e) => Some(e.clone()),
                        Ok(report) => report.failure().map(|f| match &f.outcome {
                            StatementOutcome::Failed { message, .. } => message.clone(),
                            StatementOutcome::Done { .. } => String::new(),
                        }),
                    };
                    let copied = match failure {
                        Some(message) => {
                            c.backend
                                .run(rollback, vec!["ROLLBACK".to_owned()], Box::new(|_| {}));
                            c.transfer_mark(
                                &table.name,
                                "failed",
                                format!("no rows added: {message}"),
                            );
                            c.compare
                                .borrow_mut()
                                .log
                                .push(format!("{}: failed, {message}", table.name));
                            copied
                        },
                        None => {
                            let note = format!(
                                "{} row{} added{}{}",
                                group_thousands(n),
                                if n == 1 { "" } else { "s" },
                                if left_out > 0 {
                                    format!(
                                        "; {left_out} column{} the target lacks left out",
                                        if left_out == 1 { "" } else { "s" }
                                    )
                                } else {
                                    String::new()
                                },
                                if capped {
                                    format!(
                                        " (the first {}; the source has more)",
                                        group_thousands(TRANSFER_ROWS)
                                    )
                                } else {
                                    String::new()
                                }
                            );
                            c.compare
                                .borrow_mut()
                                .log
                                .push(format!("{}: {note}", table.name));
                            c.transfer_mark(&table.name, "done", note);
                            copied + n
                        },
                    };
                    c.transfer_copy(w, run, queue, i + 1, copied);
                });
            }),
        );
    }
}
