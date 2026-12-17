//! Adapter between the Slint window and the pure Rust core.
//!
//! This is the only module that imports both `crate::ui` (the generated bindings) and the
//! domain modules, which is what keeps `model` / `store` / `tree` / `backend` free of the UI
//! toolkit.
//!
//! The flow is one-directional: a view raises an intent as a callback, the controller applies
//! it to the state it owns, and then re-publishes what the window shows. Work that talks to a
//! server goes through the [`Backend`] port and answers on a worker thread; the answer is
//! hopped back onto the UI thread with [`on_ui`], applied, and published the same way.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use crate::backend::{
    Backend, DbObject, ObjectInfo, ObjectKind, ResultSet, RunReport, ServerInfo, StatementOutcome,
    Target, TxnState, format_elapsed, group_thousands, quote_ident, rows_label,
};
mod analysis_view;
mod bindings;
mod chart_view;
mod compare_view;
mod data_grid_view;
mod designer_view;
mod dump_view;
mod erd_view;
mod export_view;
mod file_view;
mod find_view;
mod grid_view;
mod guard_view;
mod import_view;
mod maint_view;
mod mon_view;
mod navigator_view;
mod notify_view;
mod object_view;
mod outline_view;
mod page_view;
mod palette_view;
mod pivot_view;
mod query_view;
mod record_view;
mod rows_model;
mod script_run;
mod search_view;
mod sec_view;
mod servers_view;
mod values_view;
mod vault_view;

pub use bindings::install;

use grid_view::{History, ResultEdit, Which};

use crate::complete;
use crate::designer;
use crate::edits::{self, EditSet};
use crate::export;
use crate::model::{ConnectionStatus, Environment, ServerDraft, ServerProfile};
use crate::probe::{ConnectionProbe, ProbeOutcome};
use crate::risk;
use crate::sql_highlight::highlight_line;
use crate::sql_split::split_statements;
use crate::store::ServerStore;
use crate::tree::{Fetch, Load, Node, PIN_PREFIX, TreeState, kind_tag, server_node_id};
use crate::ui::{
    AppWindow, CompareRow, CompletionRow, DesignColumn, DesignFk, DesignIndex, GridCell,
    GridColumn, GridRow, HistoryRow, InspectorSection, MessageRow, PlanRow, Property, QueryTabRow,
    ResultPart, ServerRow, SqlLayer, TreeRow, ValueChoice,
};

/// Sentinel the UI uses for "nothing is selected".
const NO_SELECTION: i32 = -1;

/// The starter script, naming the run shortcut the way this platform writes it.
fn starter_sql() -> String {
    let mac = cfg!(target_os = "macos")
        || std::env::var("NUSADB_STUDIO_PLATFORM").is_ok_and(|p| p == "mac");
    STARTER_SQL.replace("@RUN@", if mac { "⌘↩" } else { "Ctrl+Enter" })
}

/// What the editor holds on a cold start: something that runs, and says how.
const STARTER_SQL: &str = "\
-- Pick a database in the navigator, then press Run or @RUN@.
-- Statements run in order. Settings decide what happens after an error.
SELECT current_database(), now();
";

/// The server an error row in the navigator belongs to: clicking the error selects the
/// server, whose inspector shows the full message.
fn error_row_server(id: &str) -> Option<u32> {
    let mut parts = id.split('\u{1f}');
    (parts.next()? == "err").then_some(())?;
    parts.next()?.parse().ok()
}

/// Scripts kept in History.
const HISTORY_LIMIT: usize = 100;

/// One past run of the editor's script.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct HistoryEntry {
    sql: String,
    /// "server / database"
    target: String,
    /// Unix seconds.
    when: u64,
    ok: bool,
    summary: String,
}

/// Inspector action labels. Kept as constants so the view and the dispatcher cannot drift.
mod action {
    pub const CONNECT: &str = "Connect";
    pub const DISCONNECT: &str = "Disconnect";
    pub const EDIT: &str = "Edit server…";
    pub const NEW_QUERY: &str = "New query here";
    pub const BROWSE: &str = "Browse data";
    pub const DETAILS: &str = "Details";
    pub const IMPORT: &str = "Import data…";
    pub const QUERY_TABLE: &str = "Query in editor";
    pub const EDIT_STRUCTURE: &str = "Edit structure…";
    pub const SHOW_DDL: &str = "Show DDL";
    pub const REFRESH_MATVIEW: &str = "Refresh data";
    pub const OPEN_DEFINITION: &str = "Open definition";
    pub const NEW_TABLE: &str = "New table…";
    pub const SECURITY: &str = "Roles & security…";
    pub const DIAGRAM: &str = "ER diagram";
    pub const COMPARE: &str = "Compare with…";
    pub const TRANSFER: &str = "Transfer data…";
    pub const RUN_SCRIPT: &str = "Run SQL file…";
    pub const GEN_SELECT: &str = "SELECT";
    pub const GEN_INSERT: &str = "INSERT";
    pub const GEN_UPDATE: &str = "UPDATE";
    pub const GEN_DELETE: &str = "DELETE";
    pub const GEN_DDL: &str = "DDL";
    pub const EXPORT_DATA: &str = "Export data…";
    pub const TABLE_SECURITY: &str = "Privileges & policies…";
    pub const COPY_NAME: &str = "Copy name";
    pub const REFRESH: &str = "Refresh";
    pub const TRUNCATE: &str = "Truncate…";
    pub const DROP: &str = "Drop…";
    pub const NEW_DATABASE: &str = "New database…";
    pub const NEW_SCHEMA: &str = "New schema…";
    pub const NEW_VIEW: &str = "New view…";
    pub const NEW_ROLE: &str = "New role…";
    pub const NEW_MATVIEW: &str = "New materialized view…";
    pub const NEW_SEQUENCE: &str = "New sequence…";
    pub const NEW_FUNCTION: &str = "New function…";
    pub const RENAME: &str = "Rename…";
    pub const DUPLICATE: &str = "Duplicate…";
    pub const EXPORT_SQL: &str = "Export as SQL…";
    pub const RECONNECT: &str = "Reconnect";
    pub const MONITOR: &str = "Open server monitor";
    pub const SERVER_INFO: &str = "Open system info";
    pub const ADD_COLUMN: &str = "Add column…";
    pub const COPY_COLUMNS: &str = "Copy column names";
    pub const REMOVE_SERVER: &str = "Remove server…";
    pub const DUPLICATE_SERVER: &str = "Duplicate server…";
    pub const PIN: &str = "Pin to top";
    pub const UNPIN: &str = "Unpin";
}

/// Which object the Data screen shows, and where in it.
#[derive(Debug, Clone)]
struct DataState {
    server: u32,
    database: String,
    schema: String,
    name: String,
    kind: ObjectKind,
    filter: String,
    /// Column name and descending?, applied on the server so paging stays correct.
    sort: Option<(String, bool)>,
    page: usize,
    total: Option<usize>,
    /// A random sample of this many percent (0 = every row), drawn with `seed` so paging
    /// through it stays consistent; tables only (`TABLESAMPLE`).
    sample: u32,
    seed: u32,
    /// Changes staged against the loaded page.
    edits: EditSet,
}

/// Why a script was sent, which decides what its answer replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunKind {
    /// The editor's script: fills the grid, JSON and messages.
    Script,
    /// EXPLAIN of the editor's script: fills the Plan tab.
    Explain,
    /// BEGIN / COMMIT / ROLLBACK from the toolbar: leaves the grid alone.
    Txn,
}

/// A run that finished while its tab was in the background, kept until the tab is shown.
#[derive(Debug, Clone)]
struct Deferred {
    kind: RunKind,
    server: u32,
    database: String,
    result: Result<RunReport, String>,
}

/// One query tab. The active tab's live state is held in the controller's own fields and the
/// window; this keeps everything for tabs in the background.
struct QueryTab {
    id: u32,
    title: String,
    sql: String,
    target: Option<(u32, String)>,
    running: bool,
    result: Option<ResultSet>,
    sort: Option<(usize, bool)>,
    result_sql: Option<String>,
    columns: ModelRc<GridColumn>,
    columns_width: f32,
    rows: ModelRc<GridRow>,
    messages: ModelRc<MessageRow>,
    json: SharedString,
    plan: ModelRc<PlanRow>,
    summary: SharedString,
    rows_note: SharedString,
    has_error: bool,
    result_tab: SharedString,
    status_rows: SharedString,
    status_timing: SharedString,
    /// The `.sql` file this tab was opened from or saved to.
    path: Option<PathBuf>,
    /// The file's text as last read or written; `None` for a tab without a file.
    saved: Option<String>,
    deferred: Option<Deferred>,
    /// Staged edits of an editable result.
    result_edit: Option<ResultEdit>,
    /// Every result set of the last run, and which one is showing.
    parts: Vec<Part>,
    part: usize,
}

/// One result set of a script run, with the statement that produced it.
#[derive(Clone)]
struct Part {
    sql: String,
    result: ResultSet,
    elapsed: std::time::Duration,
    /// Kept when the script runs again; the new result sets open beside it.
    pinned: bool,
}

impl QueryTab {
    fn new(id: u32, title: String) -> Self {
        Self {
            id,
            title,
            sql: String::new(),
            target: None,
            running: false,
            result: None,
            sort: None,
            result_sql: None,
            columns: ModelRc::default(),
            columns_width: 0.0,
            rows: ModelRc::default(),
            messages: ModelRc::default(),
            json: SharedString::new(),
            plan: ModelRc::default(),
            summary: SharedString::new(),
            rows_note: SharedString::new(),
            has_error: false,
            result_tab: "results".into(),
            status_rows: SharedString::new(),
            status_timing: SharedString::new(),
            path: None,
            saved: None,
            result_edit: None,
            parts: Vec::new(),
            part: 0,
            deferred: None,
        }
    }
}

/// An action waiting for the user to confirm it.
#[derive(Debug, Clone)]
enum Pending {
    Run(RunKind, Vec<String>),
    SaveData,
    /// Staged edits of an editable Query result.
    SaveResult,
    ApplyDesign,
    ApplySecurity,
    /// `COMMIT PREPARED '…'` or `ROLLBACK PREPARED '…'`.
    FinishPrepared(String),
    Import,
    /// Close a tab whose file has unsaved changes.
    CloseTab(u32),
    /// TRUNCATE or DROP of a navigator object.
    Destroy(Node, String),
    /// Close Studio with unsaved work.
    Quit,
    /// Disconnect a server with an open transaction or unsaved edits on it.
    Disconnect(u32),
    /// `DROP INDEX` of an HNSW index from the Vectors tab.
    DropVectorIndex(String),
    /// Take a server off the list (its saved password too).
    RemoveServer(u32),
    /// Run SQL file… on a production server.
    RunScript(u32, String),
    /// Compare › Transfer into a production database.
    Transfer,
}

/// The table open in the designer.
#[derive(Debug, Clone)]
struct DesignState {
    server: u32,
    database: String,
    /// As loaded, for an existing table; `None` while creating one.
    original: Option<designer::TableSpec>,
    spec: designer::TableSpec,
}

/// Owns Studio's state and translates UI intents into changes to it.
pub struct Controller {
    store: RefCell<ServerStore>,
    store_path: Option<PathBuf>,
    tree: RefCell<TreeState>,
    tree_filter: RefCell<String>,
    /// The navigator menu's submenus: parent label and entry, for the submenu that opens.
    menu_children: RefCell<Vec<(String, String)>>,
    /// Every entry of the navigator menu, submenus included, for the keyboard shortcuts.
    menu_all: RefCell<Vec<String>>,
    /// The row open in the record view, and its grid.
    record: Cell<Option<(Which, usize)>>,
    /// What each entry of the command palette's last search does.
    palette: RefCell<Vec<palette_view::Command>>,
    probe: Box<dyn ConnectionProbe>,
    backend: Box<dyn Backend>,
    /// The server loaded in the connection form.
    form_server: Cell<Option<u32>>,
    /// The Servers screen's filter: text and environment tag ("" for all).
    server_filter: RefCell<(String, String)>,
    /// The server whose details the Servers screen shows.
    server_focus: Cell<Option<u32>>,
    /// What is selected in the navigator.
    selection: RefCell<Option<Node>>,
    /// Columns of tables the inspector has described, by node id.
    info: RefCell<HashMap<String, Load<ObjectInfo>>>,
    /// `version()` of each server, once connected.
    versions: RefCell<HashMap<u32, String>>,
    /// Whether each connected server's session is a superuser, when the server said.
    superusers: RefCell<HashMap<u32, bool>>,
    /// The `(server, database)` the editor runs against.
    target: RefCell<Option<(u32, String)>>,
    sql: RefCell<String>,
    running: Cell<bool>,
    txn: Cell<TxnState>,
    data: RefCell<Option<DataState>>,
    data_loading: Cell<bool>,
    /// The Data screen waits for its table's key, so the first page is already in key order.
    data_awaits_key: Cell<bool>,
    /// The user confirmed quitting; the next close request goes through.
    quitting: Cell<bool>,
    /// Rows per page in the Data screen (Settings).
    page_size: Cell<usize>,
    /// Databases whose table list was asked for outside the navigator.
    catalog_requested: RefCell<std::collections::HashSet<(u32, String)>>,
    /// Scripts the History tab keeps (Settings).
    history_limit: Cell<usize>,
    /// What the name dialog is open for.
    prompt: RefCell<Option<object_view::Prompt>>,
    /// The last value given for each query parameter, offered again next time.
    param_values: RefCell<HashMap<String, String>>,
    /// An "Export as SQL…" in progress.
    dump: RefCell<Option<dump_view::Dump>>,
    /// Column widths the user dragged, per grid (see `grid_view::width_scope`), by column name.
    col_widths: RefCell<HashMap<String, HashMap<String, f32>>>,
    /// The Query result, when it can be edited in place, with its staged edits.
    result_edit: RefCell<Option<ResultEdit>>,
    /// Columns the user hid, per grid.
    col_hidden: RefCell<grid_view::Hidden>,
    /// Column order the user dragged, per grid scope, by name.
    col_order: RefCell<HashMap<String, Vec<String>>>,
    /// Undo history of staged edits, per grid.
    undo_history: RefCell<HashMap<Which, History>>,
    /// The last result shown in the Query grid, in the server's order, and the ordering the
    /// user picked on top of it.
    query_result: RefCell<Option<ResultSet>>,
    query_sort: Cell<Option<(usize, bool)>>,
    /// The statement whose result the Query grid shows, for exporting it in full.
    query_sql: RefCell<Option<String>>,
    /// Every result set of the last script run; `query_result` is `parts[part]`.
    parts: RefCell<Vec<Part>>,
    part: Cell<usize>,
    chart: RefCell<chart_view::ChartChoice>,
    pivot: RefCell<pivot_view::PivotChoice>,
    pivot_result: RefCell<Option<ResultSet>>,
    profile: RefCell<Option<analysis_view::ProfileRun>>,
    vectors: RefCell<Option<analysis_view::VectorState>>,
    search: RefCell<Option<search_view::SearchState>>,
    /// Bumped per Profile / Vectors load, so a late reply for an older one is dropped.
    analysis_serial: Cell<u64>,
    /// Vectors behind the embedding map's points, for "search from this point".
    map_rows: RefCell<Vec<String>>,
    toast_serial: Cell<i32>,
    /// The open completion popup: the word it completes, the caret, and the choices.
    completion: RefCell<Option<(complete::Word, usize, Vec<complete::Suggestion>)>>,
    caret_serial: Cell<i32>,
    /// The editor's caret as last reported, in bytes.
    caret: Cell<usize>,
    /// Which find match is selected.
    find_index: Cell<Option<usize>>,
    /// The rows currently on the Data screen.
    data_result: RefCell<Option<ResultSet>>,
    /// Scripts run, newest first.
    history: RefCell<Vec<HistoryEntry>>,
    history_path: Option<PathBuf>,
    design: RefCell<Option<DesignState>>,
    security: RefCell<Option<sec_view::SecurityState>>,
    /// The object open on the Data screen's page (its rows and its detail tabs).
    page: RefCell<Option<Node>>,
    /// The database a security read is in flight for.
    security_loading: RefCell<Option<(u32, String)>>,
    security_models: sec_view::SecurityModels,
    monitor: RefCell<Option<mon_view::MonitorState>>,
    /// The server the Monitor was told to watch, over the navigator's choice.
    monitor_pick: Cell<Option<u32>>,
    /// The last reading of every server with a metrics endpoint, for the Monitor's overview.
    fleet: RefCell<HashMap<u32, mon_view::FleetState>>,
    fleet_polled: Cell<Option<std::time::Instant>>,
    erd: RefCell<Option<erd_view::ErdState>>,
    compare: RefCell<compare_view::CompareState>,
    script: RefCell<Option<script_run::ScriptRun>>,
    script_confirmed: Cell<bool>,
    values: RefCell<Option<values_view::ValuePick>>,
    /// The outline: (offset, line, first line of code) of each statement, and which are shown.
    outline: RefCell<Vec<(usize, usize, String)>>,
    outline_shown: RefCell<Vec<usize>>,
    /// The database a diagram read is in flight for.
    erd_loading: RefCell<Option<(u32, String)>>,
    erd_boxes: Rc<VecModel<crate::ui::ErdBox>>,
    notify: RefCell<notify_view::NotifyState>,
    import: RefCell<Option<import_view::ImportState>>,
    monitor_timer: slint::Timer,
    design_model: Rc<VecModel<DesignColumn>>,
    design_index_model: Rc<VecModel<DesignIndex>>,
    design_fk_model: Rc<VecModel<DesignFk>>,
    /// After applying, reopen this table in the designer once its new shape is described.
    design_reopen: RefCell<Option<Node>>,
    /// Query tabs, in order; the active one's state lives in the fields above.
    tabs: RefCell<Vec<QueryTab>>,
    active_tab: Cell<u32>,
    next_tab: Cell<u32>,
    /// What the confirmation dialog will do if accepted.
    pending: RefCell<Option<Pending>>,
    /// The navigator's model, kept for the window's lifetime and updated in place: replacing
    /// it on every click would recreate each row between the two clicks of a double-click.
    tree_model: Rc<VecModel<TreeRow>>,
}

thread_local! {
    /// The live controller and window, for answers arriving from worker threads.
    static ACTIVE: RefCell<Option<(Rc<Controller>, Weak<AppWindow>)>> = const { RefCell::new(None) };
}

/// Run `apply` on the UI thread with the controller and window, if both still exist.
fn on_ui<F>(weak: &Weak<AppWindow>, apply: F)
where
    F: FnOnce(&Controller, &AppWindow) + Send + 'static,
{
    let _ = weak.upgrade_in_event_loop(move |window| {
        let controller = ACTIVE.with(|active| active.borrow().as_ref().map(|(c, _)| Rc::clone(c)));
        if let Some(controller) = controller {
            apply(&controller, &window);
        }
    });
}

impl Controller {
    /// Build a controller over `store`, persisted at `store_path` when given.
    #[must_use]
    pub fn new(
        store: ServerStore,
        store_path: Option<PathBuf>,
        probe: Box<dyn ConnectionProbe>,
        backend: Box<dyn Backend>,
    ) -> Self {
        let history_path = store_path
            .as_ref()
            .map(|p| p.with_file_name("history.json"));
        let history = history_path
            .as_deref()
            .map(load_history)
            .unwrap_or_default();
        Self {
            store: RefCell::new(store),
            store_path,
            tree: RefCell::new(TreeState::new()),
            tree_filter: RefCell::new(String::new()),
            menu_children: RefCell::new(Vec::new()),
            menu_all: RefCell::new(Vec::new()),
            palette: RefCell::new(Vec::new()),
            record: Cell::new(None),
            probe,
            backend,
            form_server: Cell::new(None),
            server_filter: RefCell::new((String::new(), String::new())),
            server_focus: Cell::new(None),
            selection: RefCell::new(None),
            info: RefCell::new(HashMap::new()),
            versions: RefCell::new(HashMap::new()),
            superusers: RefCell::new(HashMap::new()),
            target: RefCell::new(None),
            sql: RefCell::new(starter_sql()),
            running: Cell::new(false),
            txn: Cell::new(TxnState::Idle),
            data: RefCell::new(None),
            data_loading: Cell::new(false),
            data_awaits_key: Cell::new(false),
            quitting: Cell::new(false),
            page_size: Cell::new(200),
            catalog_requested: RefCell::new(std::collections::HashSet::new()),
            history_limit: Cell::new(HISTORY_LIMIT),
            prompt: RefCell::new(None),
            param_values: RefCell::new(HashMap::new()),
            dump: RefCell::new(None),
            col_widths: RefCell::new(HashMap::new()),
            result_edit: RefCell::new(None),
            col_hidden: RefCell::new(HashMap::new()),
            col_order: RefCell::new(HashMap::new()),
            undo_history: RefCell::new(HashMap::new()),
            tree_model: Rc::new(VecModel::default()),
            pending: RefCell::new(None),
            design: RefCell::new(None),
            security: RefCell::new(None),
            page: RefCell::new(None),
            security_loading: RefCell::new(None),
            security_models: sec_view::SecurityModels::default(),
            monitor: RefCell::new(None),
            monitor_pick: Cell::new(None),
            fleet: RefCell::new(HashMap::new()),
            fleet_polled: Cell::new(None),
            erd: RefCell::new(None),
            compare: RefCell::new(compare_view::CompareState::default()),
            script: RefCell::new(None),
            script_confirmed: Cell::new(false),
            outline: RefCell::new(Vec::new()),
            outline_shown: RefCell::new(Vec::new()),
            values: RefCell::new(None),
            erd_loading: RefCell::new(None),
            erd_boxes: Rc::new(VecModel::default()),
            notify: RefCell::new(notify_view::NotifyState::default()),
            import: RefCell::new(None),
            monitor_timer: slint::Timer::default(),
            design_model: Rc::new(VecModel::default()),
            design_index_model: Rc::new(VecModel::default()),
            design_fk_model: Rc::new(VecModel::default()),
            design_reopen: RefCell::new(None),
            tabs: RefCell::new(vec![QueryTab::new(1, "Query 1".to_owned())]),
            active_tab: Cell::new(1),
            next_tab: Cell::new(2),
            query_result: RefCell::new(None),
            query_sort: Cell::new(None),
            query_sql: RefCell::new(None),
            parts: RefCell::new(Vec::new()),
            part: Cell::new(0),
            chart: RefCell::new(chart_view::ChartChoice::default()),
            pivot: RefCell::new(pivot_view::PivotChoice::default()),
            pivot_result: RefCell::new(None),
            profile: RefCell::new(None),
            vectors: RefCell::new(None),
            search: RefCell::new(None),
            analysis_serial: Cell::new(0),
            map_rows: RefCell::new(Vec::new()),
            toast_serial: Cell::new(0),
            completion: RefCell::new(None),
            caret_serial: Cell::new(0),
            caret: Cell::new(0),
            find_index: Cell::new(None),
            data_result: RefCell::new(None),
            history: RefCell::new(history),
            history_path,
        }
    }

    // ── Publishing ──────────────────────────────────────────────────────────

    /// Push the navigator, servers, inspector and chrome into the window.
    fn publish(&self, window: &AppWindow) {
        let store = self.store.borrow();

        let rows = self.server_rows(&store);
        window.set_servers(ModelRc::new(VecModel::from(rows)));
        self.publish_server_focus(window, &store);

        let tree_rows: Vec<TreeRow> = self
            .tree
            .borrow()
            .rows(store.all(), &self.tree_filter.borrow())
            .into_iter()
            .map(|row| TreeRow {
                id: row.id.as_str().into(),
                label: row.label.as_str().into(),
                kind: row.kind.into(),
                depth: row.depth,
                expandable: row.expandable,
                expanded: row.expanded,
                status: row.status.into(),
                badge: row.badge.as_str().into(),
                dimmed: row.dimmed,
            })
            .collect();
        let chosen = self.selection.borrow().as_ref().map(Node::id);
        let at = chosen
            .and_then(|id| tree_rows.iter().position(|r| r.id.as_str() == id))
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(-1);
        window.set_tree_selected_index(at);
        sync_model(&self.tree_model, tree_rows);
        window.set_selected_node(
            self.selection
                .borrow()
                .as_ref()
                .map_or_else(SharedString::new, |n| n.id().into()),
        );

        let form = self.form_server.get();
        window.set_editing(form.is_some());
        window.set_selected_id(form.map_or(NO_SELECTION, id_for_ui));

        drop(store);
        self.publish_inspector(window);
        self.publish_target(window);
        self.security_follow(window);
        self.monitor_follow(window);
        self.erd_follow(window);
    }

    /// Load the table list of the editor's database if nothing has yet, so completion and the
    /// "Read-only" check work without first opening the database in the navigator.
    fn ensure_catalog(&self, window: &AppWindow) {
        let Some((server, database)) = self.target.borrow().clone() else {
            return;
        };
        if self.tree.borrow().catalog(server, &database).is_some() {
            return;
        }
        if self
            .catalog_requested
            .borrow_mut()
            .insert((server, database.clone()))
        {
            self.dispatch(window, Fetch::Catalog { server, database });
        }
    }

    /// The production badge in the top bar and the editor's target line.
    fn publish_target(&self, window: &AppWindow) {
        self.ensure_catalog(window);
        let store = self.store.borrow();
        let target = self.target.borrow();
        let profile = target.as_ref().and_then(|(s, _)| store.get(*s));
        match (profile, target.as_ref()) {
            (Some(profile), Some((_, database))) => {
                let live = profile.status == ConnectionStatus::Connected;
                let label = format!("{} / {}", profile.name, database);
                window.set_has_target(live);
                window.set_target_label(
                    if profile.params.read_only {
                        format!("{label} · read-only")
                    } else {
                        label
                    }
                    .into(),
                );
                window.set_connection_env(profile.environment.as_tag().into());
            },
            _ => {
                window.set_has_target(false);
                window.set_target_label(SharedString::new());
                window.set_connection_env(SharedString::new());
            },
        }
        window.set_txn_state(self.txn.get().as_tag().into());
        window.set_running(self.running.get());
    }

    /// Describe the navigator selection in the right-hand pane.
    fn publish_inspector(&self, window: &AppWindow) {
        let store = self.store.borrow();
        let tree = self.tree.borrow();
        let selection = self.selection.borrow();

        let mut title = String::new();
        let mut kind = "";
        let mut subtitle = String::new();
        let mut properties = Vec::new();
        let mut sections: Vec<InspectorSection> = Vec::new();
        let mut definition = String::new();
        let mut comment = String::new();
        let mut notes: Vec<SharedString> = Vec::new();
        let mut actions: Vec<&str> = Vec::new();

        // A folder or an entry shows its object (or the object it stands for).
        let shown = selection
            .as_ref()
            .map(|n| n.stands_for().unwrap_or_else(|| n.owner()));
        if let Some(node) = shown.as_ref()
            && let Some(profile) = store.get(node.server())
        {
            match node {
                Node::Server(_) => {
                    title.clone_from(&profile.name);
                    kind = "server";
                    subtitle = format!("Server · {}", env_label(profile.environment));
                    let live = profile.status == ConnectionStatus::Connected;
                    // The menu reads: edit, the connection, then the tools.
                    actions.push(action::EDIT);
                    actions.push(action::DUPLICATE_SERVER);
                    actions.push("-");
                    if live {
                        actions.push(action::NEW_QUERY);
                        actions.push("-");
                        actions.push(action::RECONNECT);
                        actions.push(action::DISCONNECT);
                        actions.push("-");
                        actions.push(action::MONITOR);
                    } else {
                        actions.push(action::CONNECT);
                    }
                    properties.push(property("Endpoint", &profile.params.endpoint(), true));
                    properties.push(property("User", &profile.params.user, true));
                    properties.push(property("Database", &profile.params.database, true));
                    properties.push(property(
                        "TLS",
                        if profile.params.tls { "on" } else { "off" },
                        false,
                    ));
                    properties.push(property("Status", status_label(profile.status), false));
                    if let Some(version) = self.versions.borrow().get(&profile.id) {
                        properties.push(property("Version", version, false));
                    }
                    if let Some(databases) = tree.databases(profile.id) {
                        properties.push(property("Databases", &databases.len().to_string(), false));
                    }
                    if let Some(error) = tree.databases_error(profile.id) {
                        subtitle = error.to_owned();
                    }
                },
                Node::Database { database, .. } => {
                    title.clone_from(database);
                    kind = "database";
                    subtitle = format!("Database on {}", profile.name);
                    actions.push(action::NEW_QUERY);
                    actions.push(action::NEW_TABLE);
                    actions.push(action::DIAGRAM);
                    actions.push(action::COMPARE);
                    actions.push(action::TRANSFER);
                    actions.push(action::SECURITY);
                    if let Some(catalog) = tree.catalog(profile.id, database) {
                        let user_schemas = catalog
                            .schemas
                            .iter()
                            .filter(|s| *s != "information_schema")
                            .count();
                        properties.push(property("Schemas", &user_schemas.to_string(), false));
                        push_counts(&mut properties, &catalog.objects);
                    }
                },
                Node::Schema {
                    database, schema, ..
                } => {
                    title.clone_from(schema);
                    kind = "schema";
                    subtitle = format!("Schema in {database}");
                    actions.push(action::NEW_QUERY);
                    actions.push(action::NEW_TABLE);
                    if let Some(catalog) = tree.catalog(profile.id, database) {
                        let in_schema: Vec<_> = catalog
                            .objects
                            .iter()
                            .filter(|o| o.schema == *schema)
                            .cloned()
                            .collect();
                        push_counts(&mut properties, &in_schema);
                    }
                },
                Node::Group {
                    database,
                    schema,
                    kind: group,
                    ..
                } => {
                    title = group.plural().to_owned();
                    kind = "group";
                    subtitle = format!("{schema} · {database}");
                    actions.push(action::NEW_QUERY);
                    if *group == ObjectKind::Table {
                        actions.push(action::NEW_TABLE);
                    }
                },
                Node::Object {
                    database,
                    schema,
                    name,
                    kind: object,
                    ..
                } => {
                    title.clone_from(name);
                    kind = kind_tag(*object);
                    subtitle = format!("{} in {schema} · {database}", object.noun());
                    if object.has_rows() {
                        actions.push(action::BROWSE);
                    }
                    // The full columns, constraints, indexes, triggers, policies and DDL live
                    // on the object page; this panel only summarises.
                    actions.push(action::DETAILS);
                    actions.push(action::QUERY_TABLE);
                    if *object == ObjectKind::Table {
                        actions.push(action::IMPORT);
                        actions.push(action::EDIT_STRUCTURE);
                        actions.push(action::TABLE_SECURITY);
                    }
                    if *object == ObjectKind::MaterializedView {
                        actions.push(action::REFRESH_MATVIEW);
                    }
                    match self.info.borrow().get(&node.id()) {
                        Some(Load::Ready(info)) => {
                            let described = describe_object(*object, info);
                            properties.extend(described.properties);
                            sections = described.sections;
                            definition = described.definition;
                            comment = described.comment;
                            notes = described.notes;
                        },
                        Some(Load::Failed(message)) => {
                            properties.push(property("Details", message, false));
                        },
                        Some(Load::Loading) => {
                            properties.push(property("Details", "loading…", false))
                        },
                        None => {},
                    }
                },
                Node::Folder { .. } | Node::Role { .. } | Node::Part { .. } | Node::Item { .. } => {
                },
            }
        }

        window.set_inspector_title(title.into());
        window.set_inspector_kind(kind.into());
        window.set_inspector_subtitle(subtitle.into());
        window.set_inspector_properties(ModelRc::new(VecModel::from(properties)));
        window.set_inspector_sections(ModelRc::new(VecModel::from(sections)));
        window.set_inspector_definition(definition.into());
        window.set_inspector_comment(comment.into());
        window.set_inspector_notes(ModelRc::new(VecModel::from(notes)));
        let mut maintenance = shown.as_ref().map(maint_view::offered).unwrap_or_default();
        // CHECKPOINT is for a superuser only (0.1.0-beta.23 on): not offered to another role.
        if let Some(node) = shown.as_ref()
            && self.superusers.borrow().get(&node.server()) == Some(&false)
        {
            maintenance.retain(|m| *m != maint_view::label::CHECKPOINT);
        }
        // The right-click menu: the same actions, the maintenance, then copy / refresh and
        // the destructive ones last, each group after a separator.
        if let Some(node) = shown.as_ref() {
            let live = store
                .get(node.server())
                .is_some_and(|p| p.status == ConnectionStatus::Connected);
            // Creating needs a live session; a closed server offers Connect first.
            let creating = if live {
                object_view::creating(node)
            } else {
                Vec::new()
            };
            if !creating.is_empty() && !actions.is_empty() {
                actions.push("-");
            }
            actions.extend(creating);
        }
        let mut menu: Vec<SharedString> = actions.iter().map(|a| SharedString::from(*a)).collect();
        // Tables and views: Generate SQL › and Export data….
        if selection.as_ref().and_then(object_view::sub_menu).is_none()
            && let Some(Node::Object { kind, .. }) = shown.as_ref()
            && kind.has_rows()
        {
            if !menu.is_empty() {
                menu.push("-".into());
            }
            menu.push(action::GEN_SELECT.into());
            if *kind == ObjectKind::Table {
                for a in [action::GEN_INSERT, action::GEN_UPDATE, action::GEN_DELETE] {
                    menu.push(a.into());
                }
            }
            menu.push(action::GEN_DDL.into());
            menu.push(action::EXPORT_DATA.into());
        }
        let mut extra = shown.as_ref().map(object_view::offered).unwrap_or_default();
        // Servers, databases, schemas and objects can be pinned to the top of the navigator.
        if let Some(node) = shown.as_ref()
            && matches!(
                node,
                Node::Server(_) | Node::Database { .. } | Node::Schema { .. } | Node::Object { .. }
            )
        {
            extra.insert(
                0,
                if self.is_pinned(node) {
                    action::UNPIN
                } else {
                    action::PIN
                },
            );
        }
        for group in [maintenance.clone(), extra] {
            if !group.is_empty() {
                if !menu.is_empty() {
                    menu.push("-".into());
                }
                menu.extend(group.iter().map(|m| SharedString::from(*m)));
            }
        }
        // Folders and the entries inside an object have a menu for their own level.
        if let Some(own) = selection.as_ref().and_then(object_view::sub_menu) {
            menu = own.into_iter().map(SharedString::from).collect();
        }
        let flat: Vec<String> = menu.iter().map(ToString::to_string).collect();
        let grouped = object_view::group_menu(&flat);
        self.menu_all
            .replace(flat.into_iter().filter(|l| l != "-").collect());
        self.menu_children.replace(grouped.children);
        let subs: Vec<bool> = grouped.top.iter().map(|(_, sub)| *sub).collect();
        let labels: Vec<String> = grouped.top.into_iter().map(|(label, _)| label).collect();
        let top: Vec<SharedString> = labels
            .iter()
            .map(|l| SharedString::from(l.as_str()))
            .collect();
        window.set_context_actions(ModelRc::new(VecModel::from(top)));
        window.set_context_subs(ModelRc::new(VecModel::from(subs)));
        // Where each entry sits, for the submenu beside it: entries 28px, separators 9px.
        let mut y = 4.0_f32;
        let mut ys = Vec::new();
        for label in &labels {
            ys.push(y);
            y += if label == "-" { 9.0 } else { 28.0 };
        }
        window.set_context_row_y(ModelRc::new(VecModel::from(ys)));
        window.set_context_height(y + 4.0);
        let maintenance: Vec<SharedString> =
            maintenance.into_iter().map(SharedString::from).collect();
        window.set_inspector_maintenance(ModelRc::new(VecModel::from(maintenance)));
        let actions: Vec<SharedString> = actions
            .into_iter()
            .filter(|a| *a != "-")
            .map(SharedString::from)
            .collect();
        window.set_inspector_actions(ModelRc::new(VecModel::from(actions)));
    }
}

// ── Pure helpers ────────────────────────────────────────────────────────────

fn load_history(path: &std::path::Path) -> Vec<HistoryEntry> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_history(path: &std::path::Path, history: &[HistoryEntry]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(history).map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

/// Seconds since the Unix epoch.
#[must_use]
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `then` relative to `now`: "just now", "5 min ago", "3 h ago", "2 days ago", or a date.
#[must_use]
pub fn ago(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then);
    match secs {
        0..60 => "just now".to_owned(),
        60..3_600 => format!("{} min ago", secs / 60),
        3_600..86_400 => format!("{} h ago", secs / 3_600),
        86_400..604_800 => {
            let days = secs / 86_400;
            if days == 1 {
                "yesterday".to_owned()
            } else {
                format!("{days} days ago")
            }
        },
        _ => civil_date(then),
    }
}

/// `YYYY-MM-DD` (UTC) for Unix seconds — Howard Hinnant's days-to-civil algorithm.
pub(super) fn civil_date(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0) + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The next ordering after a click on `column`: ascending → descending → none.
fn next_sort(current: Option<(usize, bool)>, column: usize) -> Option<(usize, bool)> {
    match current {
        Some((c, false)) if c == column => Some((column, true)),
        Some((c, true)) if c == column => None,
        _ => Some((column, false)),
    }
}

/// `result` with its rows ordered by `sort`; NULLs last, numbers compared as numbers.
fn sorted(result: &ResultSet, sort: Option<(usize, bool)>) -> ResultSet {
    let Some((column, descending)) = sort else {
        return result.clone();
    };
    let numeric = result.types.get(column).is_some_and(|k| is_numeric(k));
    let mut out = result.clone();
    out.rows.sort_by(|a, b| {
        let (x, y) = (
            a.get(column).cloned().flatten(),
            b.get(column).cloned().flatten(),
        );
        let order = match (&x, &y) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Greater,
            (Some(_), None) => return std::cmp::Ordering::Less,
            (Some(x), Some(y)) if numeric => match (x.parse::<f64>(), y.parse::<f64>()) {
                (Ok(x), Ok(y)) => x.total_cmp(&y),
                _ => x.cmp(y),
            },
            (Some(x), Some(y)) => x.cmp(y),
        };
        if descending { order.reverse() } else { order }
    });
    out
}

/// An EXPLAIN result as tree rows. The server indents each operator two spaces under its
/// parent and writes `Operator: detail` or `Operator (detail)`.
fn plan_rows(statement: &str, lines: &[String]) -> Vec<PlanRow> {
    let mut rows = vec![PlanRow {
        depth: 0,
        op: format!("-- {statement}").into(),
        detail: SharedString::new(),
        heading: true,
    }];
    for line in lines {
        let text = line.trim_start();
        if text.is_empty() {
            continue;
        }
        let depth = i32::try_from((line.len() - text.len()) / 2).unwrap_or(0);
        let (op, detail) = if let Some((op, detail)) = text.split_once(": ") {
            (op, detail)
        } else if let Some(at) = text.find(" (") {
            (&text[..at], &text[at + 1..])
        } else {
            (text, "")
        };
        rows.push(PlanRow {
            depth,
            op: op.into(),
            detail: detail.into(),
            heading: false,
        });
    }
    rows
}

/// Make `model` hold `rows`, touching only what changed, so unchanged rows keep their
/// on-screen elements (and with them hover state and half-finished double-clicks).
fn sync_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    // Rows are updated in place, and only the stretch that differs is inserted or removed, so
    // a row under the pointer keeps its element (a double-click on it is not lost).
    let old = model.row_count();
    let new = rows.len();
    let suffix = (0..old.min(new))
        .take_while(|i| model.row_data(old - 1 - i).as_ref() == Some(&rows[new - 1 - i]))
        .count();
    let overlap = old.min(new) - suffix;
    for (i, row) in rows.iter().enumerate().take(overlap) {
        if model.row_data(i).as_ref() != Some(row) {
            model.set_row_data(i, row.clone());
        }
    }
    if new > old {
        for (k, row) in rows[overlap..new - suffix].iter().enumerate() {
            model.insert(overlap + k, row.clone());
        }
    } else {
        for _ in 0..(old - new) {
            model.remove(overlap);
        }
    }
}

fn property(label: &str, value: &str, mono: bool) -> Property {
    noted(label, value, "", mono)
}

/// A property with a second, smaller line under it.
fn noted(label: &str, value: &str, note: &str, mono: bool) -> Property {
    Property {
        label: label.into(),
        value: value.into(),
        note: note.into(),
        mono,
    }
}

/// A first query for an object, ready to run or edit. A routine whose details are read is
/// called the way it is called (CALL for a procedure) with one NULL per parameter, each
/// labelled with its name and type.
fn starter_for(
    kind: ObjectKind,
    schema: &str,
    name: &str,
    info: Option<&crate::backend::ObjectInfo>,
) -> String {
    let qualified = format!("{}.{}", quote_ident(schema), quote_ident(name));
    match kind {
        ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView => {
            format!("SELECT *\nFROM {qualified}\nLIMIT 100;\n")
        },
        // nextval is the only way to read a sequence here, and it consumes a value — say so.
        ObjectKind::Sequence => format!(
            "-- nextval() takes the next value: running this consumes one.\nSELECT nextval('{}');\n",
            name.replace('\'', "''")
        ),
        ObjectKind::Function => {
            let detail = |label: &str| {
                info.and_then(|i| i.details.iter().find(|(l, _)| l == label))
                    .map(|(_, v)| v.as_str())
            };
            let verb = if detail("Kind") == Some("procedure") {
                "CALL"
            } else {
                "SELECT"
            };
            match detail("Parameters") {
                Some(params) if !params.trim().is_empty() => {
                    let args: Vec<String> = params
                        .split(", ")
                        .map(|p| format!("    NULL /* {} */", p.trim()))
                        .collect();
                    format!("{verb} {qualified}(\n{}\n);\n", args.join(",\n"))
                },
                Some(_) => format!("{verb} {qualified}();\n"),
                None => format!("{verb} {qualified}(/* arguments */);\n"),
            }
        },
    }
}

/// The server's message, with what to do about the errors a user can act on.
fn explain(code: Option<&str>, message: &str) -> String {
    match code {
        // NusaDB's concurrency control is optimistic: a conflicting writer fails instead of
        // waiting (docs/sql-reference.md, "Serialization conflicts").
        Some("40001") => format!(
            "{message}. Another session changed the same rows at the same moment. Reload and try again."
        ),
        Some("42501") => format!("{message}. Your role lacks that privilege."),
        Some("23505") => format!("{message}. A row with that value already exists."),
        Some("23503") => {
            format!("{message}. It is referenced by, or refers to, a row that does not match.")
        },
        Some("23502") => format!("{message}. That column needs a value."),
        _ => message.to_owned(),
    }
}

/// What the inspector shows for one described object.
struct Described {
    properties: Vec<Property>,
    sections: Vec<InspectorSection>,
    definition: String,
    comment: String,
    notes: Vec<SharedString>,
}

/// Whether an index exists because of a constraint (the key, a UNIQUE constraint, or the index
/// the engine builds for a foreign key) rather than being created on purpose.
fn index_backs_constraint(name: &str, info: &ObjectInfo) -> bool {
    info.constraints
        .iter()
        .any(|c| c.name == name || (c.kind == "FOREIGN KEY" && name.starts_with(&c.name)))
}

fn section(heading: &str, items: Vec<Property>, emphasise: bool, label_w: f32) -> InspectorSection {
    InspectorSection {
        heading: heading.into(),
        items: ModelRc::new(VecModel::from(items)),
        emphasise,
        label_w,
    }
}

/// Lay out a described object for the inspector.
///
/// Each column carries what a reader needs to use it — its type, and whether it is the key,
/// required, unique, a reference elsewhere, defaulted or commented — so the sections below it
/// are there to confirm, not to be cross-read.
fn describe_object(kind: ObjectKind, info: &ObjectInfo) -> Described {
    let mut properties = Vec::new();
    if let Some(rows) = info.row_count {
        properties.push(property(
            "Rows",
            &group_thousands(usize::try_from(rows).unwrap_or(usize::MAX)),
            false,
        ));
    }
    for (label, value) in &info.details {
        properties.push(property(label, value, false));
    }

    // A glance, not the reference: name and type of the first columns. Keys, defaults,
    // comments and everything else are on the object page (Details).
    const SHOWN: usize = 12;
    let in_pk = |name: &str| {
        info.constraints
            .iter()
            .any(|c| c.kind == "PRIMARY KEY" && c.columns.iter().any(|x| x == name))
    };
    let mut columns: Vec<Property> = info
        .columns
        .iter()
        .take(SHOWN)
        .map(|def| {
            let label = if in_pk(&def.name) {
                format!("{} \u{2022}", def.name)
            } else {
                def.name.clone()
            };
            property(&label, short_type(&def.type_spec), true)
        })
        .collect();
    if info.columns.len() > SHOWN {
        columns.push(noted(
            &format!("+ {} more", info.columns.len() - SHOWN),
            "",
            "open Details for all of them",
            false,
        ));
    }

    let counts: Vec<Property> = page_view::structure_counts(kind, info)
        .into_iter()
        .map(|(label, n)| property(label, &n.to_string(), false))
        .collect();

    let mut sections = Vec::new();
    if !columns.is_empty() {
        let heading = format!("Columns ({})", info.columns.len());
        sections.push(section(&heading, columns, true, 120.0));
    }
    if !counts.is_empty() {
        sections.push(section("Structure", counts, false, 120.0));
    }
    Described {
        properties,
        sections,
        // Definitions can run long; they are read on the object page.
        definition: String::new(),
        comment: info.comment.clone().unwrap_or_default(),
        notes: info.notes.iter().map(|n| n.as_str().into()).collect(),
    }
}

/// One "Tables: 3" line per kind of object present (tables and views always shown).
fn push_counts(properties: &mut Vec<Property>, objects: &[DbObject]) {
    for kind in ObjectKind::ALL {
        let n = objects.iter().filter(|o| o.kind == kind).count();
        if n > 0 || !matches!(kind, ObjectKind::Sequence | ObjectKind::Function) {
            properties.push(property(kind.plural(), &n.to_string(), false));
        }
    }
}

/// The compact spelling of a type name, as `psql`'s `\d` would print it.
fn short_type(name: &str) -> &str {
    match name {
        "integer" => "int",
        "bigint" => "int8",
        "smallint" => "int2",
        "boolean" => "bool",
        "double precision" => "float8",
        "real" => "float4",
        "character varying" => "varchar",
        "character" => "char",
        "timestamp with time zone" => "timestamptz",
        "timestamp without time zone" => "timestamp",
        "time with time zone" => "timetz",
        "time without time zone" => "time",
        other => other,
    }
}

const fn env_label(env: Environment) -> &'static str {
    match env {
        Environment::Prod => "production",
        Environment::Staging => "staging",
        Environment::Dev => "development",
    }
}

const fn status_label(status: ConnectionStatus) -> &'static str {
    match status {
        ConnectionStatus::Connected => "connected",
        ConnectionStatus::Connecting => "connecting…",
        ConnectionStatus::Error => "could not connect",
        ConnectionStatus::Disconnected => "not connected",
    }
}

/// The first line of a statement that is not a comment, shortened for one line of UI.
fn first_line(sql: &str) -> &str {
    let line = sql
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("--"))
        .unwrap_or("");
    match line.char_indices().nth(120) {
        Some((cut, _)) => &line[..cut],
        None => line,
    }
}

/// Whether a statement changes what the navigator shows.
fn changes_schema(sql: &str) -> bool {
    let body: String = sql
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join(" ");
    let word = body
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(word.as_str(), "CREATE" | "DROP" | "ALTER")
}

/// The Messages tab: one line per statement that ran.
fn messages(report: &RunReport) -> Vec<MessageRow> {
    report
        .statements
        .iter()
        .map(|s| match &s.outcome {
            StatementOutcome::Done { tag, result } => MessageRow {
                ok: true,
                title: if tag.is_empty() {
                    format!("{} returned", rows_label(result.rows.len()))
                } else {
                    tag.clone()
                }
                .into(),
                detail: first_line(&s.sql).into(),
                time: format_elapsed(s.elapsed).into(),
            },
            StatementOutcome::Failed { code, message } => MessageRow {
                ok: false,
                title: match code {
                    Some(code) => format!("{message}  [{code}]"),
                    None => message.clone(),
                }
                .into(),
                detail: first_line(&s.sql).into(),
                time: format_elapsed(s.elapsed).into(),
            },
        })
        .collect()
}

/// Types the grid right-aligns.
fn is_numeric(kind: &str) -> bool {
    matches!(kind, "int" | "float" | "numeric")
}

/// Column headers sized from their content, the total width, and the rows as cells.
fn grid(
    result: &ResultSet,
    limit: usize,
    sort: Option<(usize, bool)>,
    user_widths: &HashMap<String, f32>,
) -> (Vec<GridColumn>, f32, Vec<GridRow>) {
    let sample = result.rows.iter().take(200);
    let mut widths: Vec<usize> = result
        .columns
        .iter()
        .zip(result.types.iter().chain(std::iter::repeat(&String::new())))
        .map(|(name, kind)| name.chars().count() + kind.chars().count() + 2)
        .collect();
    for row in sample {
        for (i, value) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                let len = value.as_ref().map_or(4, |v| v.chars().count());
                *w = (*w).max(len);
            }
        }
    }
    let columns: Vec<GridColumn> = result
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let kind = result.types.get(i).cloned().unwrap_or_default();
            let chars = widths.get(i).copied().unwrap_or(8);
            #[allow(clippy::cast_precision_loss)]
            let px = user_widths
                .get(name)
                .copied()
                .unwrap_or_else(|| (chars as f32).mul_add(7.4, 24.0).clamp(72.0, 380.0));
            GridColumn {
                name: name.as_str().into(),
                sort: match sort {
                    Some((c, false)) if c == i => "asc",
                    Some((c, true)) if c == i => "desc",
                    _ => "",
                }
                .into(),
                numeric: is_numeric(&kind),
                kind: kind.into(),
                width: px,
                offset: 0.0,
                pos: i32::try_from(i).unwrap_or(0),
            }
        })
        .collect();
    let mut columns = columns;
    let mut running = 0.0;
    for column in &mut columns {
        column.offset = running;
        running += column.width;
    }
    let total = running;
    // Vectors are shown cut short ("[0.12, 0.5, …] 768d") and edited in the value panel.
    let vectors: Vec<bool> = result.types.iter().map(|t| t == "vector").collect();
    let rows = result
        .rows
        .iter()
        .take(limit)
        .map(|row| GridRow {
            cells: ModelRc::new(VecModel::from(
                row.iter()
                    .enumerate()
                    .map(|(i, value)| {
                        let vector = vectors.get(i).copied().unwrap_or(false);
                        GridCell {
                            // One line per cell; a newline inside a value would break the row.
                            text: match value.as_deref() {
                                Some(v) if vector => crate::vector::compact(v).into(),
                                Some(v) => v.replace(['\n', '\r'], " ").into(),
                                None => SharedString::new(),
                            },
                            null: value.is_none(),
                            state: SharedString::new(),
                            // A cut-short vector is edited in the value panel, whole.
                            long: value.as_deref().is_some_and(|v| {
                                v.contains(['\n', '\r'])
                                    || (vector && crate::vector::compact(v) != v)
                            }),
                        }
                    })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    (columns, total, rows)
}

/// The result as a JSON array of objects, numbers kept as numbers.
fn to_json(result: &ResultSet) -> String {
    let rows: Vec<serde_json::Value> = result
        .rows
        .iter()
        .take(JSON_PREVIEW_ROWS)
        .map(|row| {
            let object: serde_json::Map<String, serde_json::Value> = result
                .columns
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let kind = result.types.get(i).map_or("", String::as_str);
                    (
                        name.clone(),
                        export::json_value(row.get(i).cloned().flatten(), kind),
                    )
                })
                .collect();
            serde_json::Value::Object(object)
        })
        .collect();
    let text = serde_json::to_string_pretty(&rows).unwrap_or_default();
    if result.rows.len() > JSON_PREVIEW_ROWS {
        format!(
            "// The first {} of {} rows. Export as JSON writes every row.\n{text}",
            group_thousands(JSON_PREVIEW_ROWS),
            group_thousands(result.rows.len())
        )
    } else {
        text
    }
}

/// Rows the JSON tab shows; text for millions of rows would only stall the window.
const JSON_PREVIEW_ROWS: usize = 5_000;

/// The value panel's binary view: a hex dump of a bytea value, and its picture when it is an
/// image (written to a temporary file, which is how Slint loads one).
pub(super) fn preview_binary(window: &AppWindow, text: &str) {
    let preview = window.global::<crate::ui::CellPreview>();
    let Some(bytes) = crate::binary::bytes_of(text) else {
        preview.set_binary(false);
        return;
    };
    preview.set_binary(true);
    preview.set_hex(crate::binary::hex_dump(&bytes, 4096).into());
    let picture = crate::binary::image_kind(&bytes).and_then(|ext| {
        let path = std::env::temp_dir().join(format!("nusadb-studio-preview.{ext}"));
        std::fs::write(&path, &bytes).ok()?;
        slint::Image::load_from_path(&path).ok()
    });
    preview.set_has_picture(picture.is_some());
    preview.set_mode(if picture.is_some() { "image" } else { "hex" }.into());
    if let Some(image) = picture {
        preview.set_picture(image);
    }
}

/// Push the colour layers and line numbers for `sql` into the editor.
fn publish_editor(window: &AppWindow, sql: &str) {
    let cols = usize::try_from(window.global::<crate::ui::EditorWrap>().get_cols()).unwrap_or(0);
    let layers: Vec<SqlLayer> = sql_layers(sql, cols)
        .into_iter()
        .map(|(kind, text)| SqlLayer {
            kind: kind.into(),
            text: text.into(),
        })
        .collect();
    window.set_sql_layers(ModelRc::new(VecModel::from(layers)));
    window.set_sql_line_numbers(line_numbers(sql, cols).into());
}

/// The gutter text for `sql`: one number per line, and a blank gutter line for each extra
/// screen line a long line takes when the editor wraps at `cols` characters (0: no wrap).
fn line_numbers(sql: &str, cols: usize) -> String {
    let mut out = Vec::new();
    for (i, line) in sql.split('\n').enumerate() {
        out.push((i + 1).to_string());
        let chars: Vec<char> = line.trim_end_matches('\r').chars().collect();
        out.extend(std::iter::repeat_n(
            String::new(),
            wrap_breaks(&chars, cols).len(),
        ));
    }
    out.join("\n")
}

/// Where a line of the editor wraps at `cols` characters (0: never): the indices that start
/// a new screen line. Breaks fall anywhere, as the editor's character wrap does, except that
/// spaces at the edge hang on the line they end instead of starting the next one.
fn wrap_breaks(line: &[char], cols: usize) -> Vec<usize> {
    let mut breaks = Vec::new();
    if cols == 0 {
        return breaks;
    }
    let mut col = 0;
    let mut i = 0;
    while i < line.len() {
        if col == cols {
            while i < line.len() && line[i].is_whitespace() {
                i += 1;
            }
            if i >= line.len() {
                break;
            }
            breaks.push(i);
            col = 0;
        }
        col += 1;
        i += 1;
    }
    breaks
}

/// Split editor text into one layer per token kind. In each layer, characters of other kinds
/// become spaces (tabs are kept as tabs), so with a monospaced face every layer lines up with
/// the source character for character.
fn sql_layers(sql: &str, cols: usize) -> Vec<(&'static str, String)> {
    // Each line as (character, kind) pairs.
    let lines: Vec<Vec<(char, &'static str)>> = sql
        .split('\n')
        .map(|line| {
            highlight_line(line.trim_end_matches('\r'))
                .into_iter()
                .flat_map(|token| {
                    let kind = token.kind.as_tag();
                    token
                        .text
                        .chars()
                        .map(move |c| (c, kind))
                        .collect::<Vec<_>>()
                })
                .collect()
        })
        .collect();

    let mut kinds: Vec<&'static str> = Vec::new();
    for &(_, kind) in lines.iter().flatten() {
        if kind != "space" && !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }

    kinds
        .into_iter()
        .map(|kind| {
            let text = lines
                .iter()
                .map(|line| {
                    // While wrapping, the layers break where the editor's text does: the
                    // breaks come from the source line, so every layer agrees.
                    let source: Vec<char> = line.iter().map(|&(c, _)| c).collect();
                    let breaks = wrap_breaks(&source, cols);
                    let mut out = String::new();
                    for (i, &(c, k)) in line.iter().enumerate() {
                        if breaks.contains(&i) {
                            out.push('\n');
                        }
                        out.push(if k == kind || c == '\t' { c } else { ' ' });
                    }
                    // Trailing spaces go, but not the line breaks just added.
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out
                })
                .collect::<Vec<_>>()
                .join("\n");
            (kind, text)
        })
        .collect()
}

/// Narrow a store identity to the `int` Slint uses.
fn id_for_ui(id: u32) -> i32 {
    i32::try_from(id).unwrap_or(NO_SELECTION)
}

fn read_draft(window: &AppWindow) -> ServerDraft {
    ServerDraft {
        name: window.get_draft_name().to_string(),
        host: window.get_draft_host().to_string(),
        port: window.get_draft_port().to_string(),
        user: window.get_draft_user().to_string(),
        password: window.get_draft_password().to_string(),
        database: window.get_draft_database().to_string(),
        tls: window.get_draft_tls(),
        ca_path: window.get_draft_ca_path().to_string(),
        environment: Environment::from_tag(window.get_draft_env().as_str()),
        metrics: window.get_draft_metrics().to_string(),
        remember: window.get_draft_remember(),
        folder: window.get_draft_folder().to_string(),
        ssh_on: window.get_draft_ssh_on(),
        ssh_host: window.get_draft_ssh_host().to_string(),
        ssh_port: window.get_draft_ssh_port().to_string(),
        ssh_user: window.get_draft_ssh_user().to_string(),
        ssh_key: window.get_draft_ssh_key().to_string(),
        ssh_password: window.get_draft_ssh_password().to_string(),
        read_only: window.get_draft_read_only(),
        init_sql: window.get_draft_init_sql().into(),
    }
}

fn write_draft(window: &AppWindow, draft: &ServerDraft) {
    window.set_draft_name(draft.name.as_str().into());
    window.set_draft_host(draft.host.as_str().into());
    window.set_draft_port(draft.port.as_str().into());
    window.set_draft_user(draft.user.as_str().into());
    window.set_draft_password(draft.password.as_str().into());
    window.set_draft_database(draft.database.as_str().into());
    window.set_draft_env(draft.environment.as_tag().into());
    window.set_draft_tls(draft.tls);
    window.set_draft_ca_path(draft.ca_path.as_str().into());
    window.set_draft_metrics(draft.metrics.as_str().into());
    window.set_draft_remember(draft.remember);
    window.set_draft_folder(draft.folder.as_str().into());
    window.set_draft_ssh_on(draft.ssh_on);
    window.set_draft_ssh_host(draft.ssh_host.as_str().into());
    window.set_draft_ssh_port(draft.ssh_port.as_str().into());
    window.set_draft_ssh_user(draft.ssh_user.as_str().into());
    window.set_draft_ssh_key(draft.ssh_key.as_str().into());
    window.set_draft_ssh_password(draft.ssh_password.as_str().into());
    window.set_draft_read_only(draft.read_only);
    window.set_draft_init_sql(draft.init_sql.as_str().into());
}

fn clear_feedback(window: &AppWindow) {
    window.set_form_error(SharedString::new());
    clear_result(window);
}

fn clear_result(window: &AppWindow) {
    window.set_test_state("idle".into());
    window.set_test_message(SharedString::new());
}

fn render_outcome(outcome: &ProbeOutcome) -> (&'static str, String) {
    match outcome {
        ProbeOutcome::Reachable { detail } => ("ok", detail.clone()),
        ProbeOutcome::Failed { message } => ("error", message.clone()),
        ProbeOutcome::Unavailable { reason } => ("info", reason.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_model_ends_with_the_new_rows_whatever_changed() {
        let model = VecModel::from(vec![1, 2, 3, 4]);
        for target in [
            vec![1, 2, 9, 3, 4],
            vec![1, 4],
            vec![],
            vec![5, 6, 7],
            vec![5, 6, 7],
        ] {
            sync_model(&model, target.clone());
            assert_eq!(model.iter().collect::<Vec<_>>(), target);
        }
    }

    #[test]
    fn wrapped_lines_leave_blank_gutter_lines() {
        assert_eq!(line_numbers("a\nb", 0), "1\n2");
        assert_eq!(line_numbers("abcdefghij\nb", 4), "1\n\n\n2");
        // A space at the edge hangs: "abcd efgh" at 4 is two screen lines, not three.
        assert_eq!(
            wrap_breaks(&"abcd efgh".chars().collect::<Vec<_>>(), 4),
            [5]
        );
        assert_eq!(line_numbers("", 4), "1");
    }

    #[test]
    fn every_layer_lines_up_with_the_source_column_for_column() {
        let source = "SELECT 'é', 1 -- note\n\tFROM t;";
        let layers = sql_layers(source, 0);
        let source_lines: Vec<Vec<char>> =
            source.split('\n').map(|l| l.chars().collect()).collect();
        for (_, text) in &layers {
            for (layer_line, src) in text.split('\n').zip(&source_lines) {
                for (i, c) in layer_line.chars().enumerate() {
                    assert!(
                        c == ' ' || c == src[i],
                        "layer char {c:?} at {i} is not the source's {:?}",
                        src[i]
                    );
                }
            }
            assert_eq!(text.split('\n').count(), 2);
        }
        let kinds: Vec<&str> = layers.iter().map(|(k, _)| *k).collect();
        assert!(
            kinds.contains(&"keyword") && kinds.contains(&"string") && kinds.contains(&"comment")
        );
    }

    #[test]
    fn overlaying_the_layers_rebuilds_the_source() {
        let source = "SELECT a, 'x y' FROM t WHERE n = 2;";
        let mut rebuilt: Vec<char> = vec![' '; source.chars().count()];
        for (_, text) in sql_layers(source, 0) {
            for (i, c) in text.chars().enumerate() {
                if c != ' ' {
                    rebuilt[i] = c;
                }
            }
        }
        assert_eq!(rebuilt.into_iter().collect::<String>(), source);
    }

    #[test]
    fn the_starter_buffer_holds_one_runnable_statement() {
        assert_eq!(split_statements(&starter_sql()).len(), 1);
    }

    #[test]
    fn a_statement_is_labelled_by_its_first_line_of_code() {
        assert_eq!(first_line("-- why\n  SELECT 1\n  FROM t"), "SELECT 1");
    }

    #[test]
    fn schema_changes_are_recognised_past_leading_comments() {
        assert!(changes_schema("-- make it\ncreate table t (id int)"));
        assert!(changes_schema("DROP VIEW v"));
        assert!(!changes_schema("SELECT 'create'"));
    }

    #[test]
    fn grid_columns_are_sized_and_numbers_right_aligned() {
        let result = ResultSet {
            columns: vec!["id".into(), "name".into()],
            types: vec!["int".into(), "text".into()],
            rows: vec![vec![Some("1".into()), None]],
        };
        let (columns, total, rows) = grid(&result, 10, Some((0, true)), &HashMap::new());
        assert_eq!(columns[0].sort, "desc");
        assert!(columns[0].numeric && !columns[1].numeric);
        assert!(columns.iter().all(|c| c.width >= 72.0));
        assert!((total - columns.iter().map(|c| c.width).sum::<f32>()).abs() < f32::EPSILON);
        assert!(rows[0].cells.row_data(1).is_some_and(|c| c.null));
    }

    #[test]
    fn sorting_puts_nulls_last_and_compares_numbers_as_numbers() {
        let result = ResultSet {
            columns: vec!["n".into()],
            types: vec!["int".into()],
            rows: vec![vec![Some("10".into())], vec![None], vec![Some("9".into())]],
        };
        let up = sorted(&result, Some((0, false)));
        assert_eq!(
            up.rows,
            vec![vec![Some("9".into())], vec![Some("10".into())], vec![None]]
        );
        let down = sorted(&result, Some((0, true)));
        assert_eq!(down.rows[0], vec![Some("10".into())]);
        assert_eq!(next_sort(None, 2), Some((2, false)));
        assert_eq!(next_sort(Some((2, false)), 2), Some((2, true)));
        assert_eq!(next_sort(Some((2, true)), 2), None);
        assert_eq!(next_sort(Some((1, true)), 2), Some((2, false)));
    }

    #[test]
    fn plans_become_an_indented_tree() {
        let lines = vec![
            "Project (4 column(s))".to_owned(),
            "  Filter".to_owned(),
            "    IndexScan: customers using customers_pkey".to_owned(),
        ];
        let rows = plan_rows("SELECT 1", &lines);
        assert!(rows[0].heading);
        assert_eq!(
            (rows[1].depth, rows[1].op.as_str(), rows[1].detail.as_str()),
            (0, "Project", "(4 column(s))")
        );
        assert_eq!((rows[3].depth, rows[3].op.as_str()), (2, "IndexScan"));
        assert_eq!(rows[3].detail, "customers using customers_pkey");
    }

    #[test]
    fn times_read_relative_then_as_dates() {
        assert_eq!(ago(1_000, 990), "just now");
        assert_eq!(ago(10_000, 10_000 - 300), "5 min ago");
        assert_eq!(ago(100_000, 100_000 - 86_400), "yesterday");
        assert_eq!(civil_date(1_764_028_800), "2025-11-25");
        assert_eq!(
            ago(1_764_028_800 + 30 * 86_400, 1_764_028_800),
            "2025-11-25"
        );
    }

    #[test]
    fn json_keeps_numbers_booleans_and_nulls_typed() {
        let result = ResultSet {
            columns: vec!["n".into(), "b".into(), "t".into()],
            types: vec!["int".into(), "bool".into(), "text".into()],
            rows: vec![vec![Some("42".into()), Some("true".into()), None]],
        };
        let json: serde_json::Value = serde_json::from_str(&to_json(&result)).unwrap();
        assert_eq!(json[0]["n"], 42);
        assert_eq!(json[0]["b"], true);
        assert!(json[0]["t"].is_null());
    }

    #[test]
    fn a_routine_starts_as_the_call_it_takes() {
        let mut info = crate::backend::ObjectInfo {
            details: vec![
                ("Kind".to_owned(), "procedure".to_owned()),
                ("Parameters".to_owned(), "a int, OUT t int".to_owned()),
            ],
            ..Default::default()
        };
        assert_eq!(
            super::starter_for(ObjectKind::Function, "s2", "po", Some(&info)),
            "CALL \"s2\".\"po\"(\n    NULL /* a int */,\n    NULL /* OUT t int */\n);\n"
        );
        info.details = vec![
            ("Kind".to_owned(), "function".to_owned()),
            ("Parameters".to_owned(), String::new()),
        ];
        assert_eq!(
            super::starter_for(ObjectKind::Function, "public", "now2", Some(&info)),
            "SELECT \"public\".\"now2\"();\n"
        );
    }
}

/// Whether a confirmation reason is a SQL statement (shown as code) rather than a sentence.
fn is_statement(reason: &str) -> bool {
    const VERBS: [&str; 12] = [
        "DROP", "TRUNCATE", "DELETE", "UPDATE", "ALTER", "CREATE", "GRANT", "REVOKE", "COMMIT",
        "ROLLBACK", "INSERT", "REFRESH",
    ];
    let first = reason.split_whitespace().next().unwrap_or_default();
    VERBS.contains(&first)
        && !reason.contains(": ")
        && !reason.ends_with('.')
        && !reason.contains(" on a production server")
}

#[cfg(test)]
mod confirm_tests {
    use super::is_statement;

    #[test]
    fn statements_and_sentences() {
        assert!(is_statement("DROP SCHEMA \"x\" CASCADE"));
        assert!(is_statement("COMMIT PREPARED 'g1'"));
        assert!(!is_statement("TRUNCATE zz: deletes every row"));
        assert!(!is_statement(
            "The changes since it was last saved will be lost."
        ));
        assert!(!is_statement("DROP TABLE t on a production server"));
    }
}

/// Tab label of result set `index`: the table it reads,
/// numbered only when the same name comes up more than once.
fn part_label(index: usize, sql: &str, parts: &[Part]) -> String {
    let name = |sql: &str| {
        crate::result_source::single_table(sql)
            .ok()
            .map(|s| s.table)
    };
    let Some(table) = name(sql) else {
        return format!("Result {}", index + 1);
    };
    let same: Vec<usize> = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| name(&p.sql).as_deref() == Some(table.as_str()))
        .map(|(i, _)| i)
        .collect();
    if same.len() > 1 {
        let nth = same.iter().position(|i| *i == index).unwrap_or(0) + 1;
        format!("{table} ({nth})")
    } else {
        table
    }
}
