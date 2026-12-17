//! The Monitor screen: a server's Prometheus endpoint read at the chosen interval while the screen
//! is open, and the prepared transactions of the database the navigator points at.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::{AppWindow, Controller, Pending, ago, explain, on_ui, unix_now};
use crate::backend::{RunReport, StatementOutcome};
use crate::metrics::{self, Series, Snapshot};
use crate::ui::{
    MonDb, MonLine, MonServer, MonSession, MonSetting, MonTile, MonXact, MonitorStore,
};

/// Seconds between readings, as the Refresh list offers them.
const INTERVALS: [u64; 5] = [1, 2, 5, 10, 30];
/// The activity chart's windows, in seconds.
const WINDOWS: [f64; 4] = [60.0, 300.0, 900.0, 3600.0];
/// One server in the activity chart: its name, its points (seconds ago, value) and whether it
/// is the watched one.
type Line = (String, Vec<(f64, f64)>, bool);

/// Servers the chart sets side by side at most: one per series colour.
const COMPARE_MAX: usize = 8;
/// Settings read with SHOW for the Settings panel; the empty ones are left out.
const SETTINGS: [&str; 12] = [
    "server_version",
    "server_encoding",
    "client_encoding",
    "TimeZone",
    "DateStyle",
    "IntervalStyle",
    "transaction_isolation",
    "default_transaction_isolation",
    "statement_timeout",
    "lock_timeout",
    "idle_in_transaction_session_timeout",
    "work_mem",
];
/// A setting the server gives as a bare byte count (`841327411B`), with its size beside it.
fn readable(value: &str) -> String {
    match value.strip_suffix('B').and_then(|n| n.parse::<u64>().ok()) {
        Some(n) if n >= 1024 => format!("{} ({value})", crate::driver::bytes(n)),
        _ => value.to_owned(),
    }
}

/// Errors above this share of statements make the health strip a warning.
const ERROR_SHARE_ALERT: f64 = 5.0;

/// The tiles' sparklines: the last sixty readings.
const HISTORY: usize = 60;
/// The sparkline's box, as `MonTile.path` is drawn in.
const SPARK_W: f64 = 200.0;
const SPARK_H: f64 = 36.0;

/// Whether a server shows in the overview under the filter: `text` in its name, host or folder
/// (any case), its environment when one is picked, and only trouble when `problems` is on.
fn fleet_matches(
    fields: [&str; 3],
    env: &str,
    state: &str,
    text: &str,
    env_filter: &str,
    problems: bool,
) -> bool {
    let text = text.trim().to_lowercase();
    (text.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(&text)))
        && (env_filter.is_empty() || env == env_filter)
        && (!problems || needs_attention(state))
}

fn needs_attention(state: &str) -> bool {
    matches!(state, "warn" | "bad" | "down")
}

/// One server's last reading, for the overview of every server.
#[derive(Debug, Clone, Default)]
pub(super) struct FleetState {
    last: Option<(Instant, Snapshot)>,
    in_flight: bool,
    /// "ok" | "warn" | "bad" | "down" | "loading"
    state: String,
    active: String,
    qps: String,
    eps: String,
    note: String,
    /// The same readings as the watched server's history, so the chart can set servers side by
    /// side and a server picked later starts with its line already drawn.
    history: VecDeque<(Instant, [f64; 4])>,
}

/// The server being watched.
#[derive(Debug, Clone)]
pub(super) struct MonitorState {
    server: u32,
    url: String,
    last: Option<(Instant, Snapshot)>,
    active: Series,
    queries: Series,
    errors: Series,
    connections: Series,
    in_flight: bool,
    /// Every reading's rates for the activity chart: when, then statements/s, errors/s, active
    /// connections and new connections/s. An hour at most.
    history: VecDeque<(Instant, [f64; 4])>,
    last_poll: Option<Instant>,
    /// The last reading as Prometheus text.
    raw: String,
    /// The databases of the Sessions panel, row for row.
    sessions: Vec<String>,
    /// gids of the prepared transactions shown, row for row.
    xacts: Vec<String>,
    /// The database those were read from.
    xacts_db: Option<(u32, String)>,
}

impl MonitorState {
    fn new(server: u32, url: String) -> Self {
        Self {
            server,
            url,
            last: None,
            active: Series::new(HISTORY),
            queries: Series::new(HISTORY),
            errors: Series::new(HISTORY),
            connections: Series::new(HISTORY),
            in_flight: false,
            history: VecDeque::new(),
            last_poll: None,
            raw: String::new(),
            sessions: Vec::new(),
            xacts: Vec::new(),
            xacts_db: None,
        }
    }
}

/// Readings older than the longest window are dropped.
fn trim(history: &mut VecDeque<(Instant, [f64; 4])>, now: Instant) {
    while history
        .front()
        .is_some_and(|(at, _)| now.duration_since(*at).as_secs_f64() > WINDOWS[3] + 5.0)
    {
        history.pop_front();
    }
}

/// A duration for the Sessions panel: `0.4 s`, `12 s`, `3 min`, `2 h`.
fn span(secs: f64) -> String {
    if secs < 10.0 {
        format!("{secs:.1} s")
    } else if secs < 120.0 {
        format!("{secs:.0} s")
    } else if secs < 7200.0 {
        format!("{:.0} min", secs / 60.0)
    } else {
        format!("{:.0} h", secs / 3600.0)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(value: f64) -> String {
    crate::backend::group_thousands(value.max(0.0).round() as usize)
}

fn tile(
    label: &str,
    value: String,
    unit: &str,
    sub: String,
    series: &Series,
    alert: bool,
) -> MonTile {
    let values = series.values();
    MonTile {
        label: label.into(),
        value: value.into(),
        unit: unit.into(),
        sub: sub.into(),
        path: metrics::sparkline(&values, SPARK_W, SPARK_H, series.max() * 1.15).into(),
        alert,
    }
}

impl Controller {
    /// The server the Monitor watches: the one picked in the Monitor, else the one the
    /// navigator points at.
    fn monitor_server(&self) -> Option<u32> {
        if let Some(id) = self.monitor_pick.get()
            && self.store.borrow().get(id).is_some()
        {
            return Some(id);
        }
        if let Some((server, _)) = self.target.borrow().as_ref() {
            return Some(*server);
        }
        self.selection
            .borrow()
            .as_ref()
            .map(crate::tree::Node::server)
    }

    /// The Monitor was opened, or the navigator or a server's endpoint changed while it is open.
    pub(super) fn monitor_follow(&self, window: &AppWindow) {
        if window.get_screen() != "monitor" {
            return;
        }
        // The overview of every server: read at once the first time, then with the timer.
        if self.fleet_polled.get().is_none() {
            self.monitor_fleet(window);
        } else {
            self.monitor_fleet_publish(window);
        }
        let Some(server) = self.monitor_server() else {
            window.set_mon_state(SharedString::new());
            return;
        };
        let (name, url) = {
            let store = self.store.borrow();
            let Some(profile) = store.get(server) else {
                return;
            };
            (profile.name.clone(), profile.metrics.clone())
        };
        window.set_mon_server(name.into());
        window.set_mon_endpoint(url.as_str().into());
        let same = self
            .monitor
            .borrow()
            .as_ref()
            .is_some_and(|m| m.server == server && m.url == url);
        if !same {
            // Start from what the overview has already read, so the line is there at once.
            let (seen, last) = self
                .fleet
                .borrow()
                .get(&server)
                .map(|f| (f.history.clone(), f.last.clone()))
                .unwrap_or_default();
            self.monitor.replace((!url.is_empty()).then(|| {
                let mut m = MonitorState::new(server, url.clone());
                for (_, [queries, errors, active, connections]) in &seen {
                    m.queries.push(*queries);
                    m.errors.push(*errors);
                    m.active.push(*active);
                    m.connections.push(*connections);
                }
                m.history = seen;
                // The first reading of its own then already has rates to show.
                m.last = last;
                m
            }));
            if url.is_empty() {
                window.set_mon_state("no-endpoint".into());
                return;
            }
            window.set_mon_state("loading".into());
            let store = window.global::<MonitorStore>();
            store.set_issues(ModelRc::new(VecModel::<SharedString>::default()));
            store.set_health("ok".into());
            self.monitor_chart(window);
            self.monitor_poll(window);
            self.monitor_xacts(window);
            self.monitor_settings(window);
            self.monitor_sessions(window);
            return;
        }
        // Same server, but the navigator may have moved to another of its databases.
        let target = self.target.borrow().clone();
        let stale = self
            .monitor
            .borrow()
            .as_ref()
            .is_some_and(|m| m.xacts_db != target);
        if stale {
            self.monitor_xacts(window);
        }
    }

    /// The one-second timer fired: a reading when the chosen interval has passed, and the
    /// sessions every time.
    pub(super) fn monitor_tick(&self, window: &AppWindow) {
        if window.get_screen() != "monitor" || window.get_mon_paused() {
            return;
        }
        let every = INTERVALS
            .get(usize::try_from(window.global::<MonitorStore>().get_interval()).unwrap_or(1))
            .copied()
            .unwrap_or(2);
        let due = self.monitor.borrow().as_ref().is_some_and(|m| {
            m.last_poll
                .is_none_or(|at| at.elapsed().as_secs_f64() + 0.2 >= every as f64)
        });
        if due {
            self.monitor_poll(window);
        }
        let fleet_due = self
            .fleet_polled
            .get()
            .is_none_or(|at| at.elapsed().as_secs_f64() + 0.2 >= every as f64);
        if fleet_due {
            self.monitor_fleet(window);
        }
        self.monitor_sessions(window);
    }

    /// Watch `server` from now on, whatever the navigator shows.
    pub(super) fn monitor_pick_server(&self, window: &AppWindow, server: i32) {
        let Ok(id) = u32::try_from(server) else {
            return;
        };
        self.monitor_pick.set(Some(id));
        self.monitor_follow(window);
        self.monitor_fleet_publish(window);
        self.monitor_chart(window);
    }

    /// Read every saved server that has a metrics endpoint.
    pub(super) fn monitor_fleet(&self, window: &AppWindow) {
        self.fleet_polled.set(Some(Instant::now()));
        let targets: Vec<(u32, String)> = self
            .store
            .borrow()
            .all()
            .filter(|p| !p.metrics.is_empty())
            .map(|p| (p.id, p.metrics.clone()))
            .collect();
        for (id, url) in targets {
            {
                let mut fleet = self.fleet.borrow_mut();
                let entry = fleet.entry(id).or_insert_with(|| FleetState {
                    state: "loading".to_owned(),
                    ..FleetState::default()
                });
                if entry.in_flight {
                    continue;
                }
                entry.in_flight = true;
            }
            let weak = window.as_weak();
            self.backend.scrape(
                url,
                Box::new(move |result| {
                    on_ui(&weak, move |c, w| c.monitor_fleet_read(w, id, result));
                }),
            );
        }
        self.monitor_fleet_publish(window);
    }

    fn monitor_fleet_read(&self, window: &AppWindow, id: u32, result: Result<String, String>) {
        {
            let mut fleet = self.fleet.borrow_mut();
            let Some(f) = fleet.get_mut(&id) else {
                return;
            };
            f.in_flight = false;
            let snap = result
                .ok()
                .map(|body| Snapshot::from_samples(&metrics::parse(&body)))
                .filter(|s| s.recognised);
            match snap {
                None => {
                    f.state = "down".to_owned();
                    f.note = "the metrics endpoint did not answer".to_owned();
                    f.last = None;
                    // Figures from an earlier reading would read as current.
                    f.active.clear();
                    f.qps.clear();
                    f.eps.clear();
                },
                Some(snap) => {
                    let now = Instant::now();
                    let rates = f.last.as_ref().and_then(|(at, before)| {
                        metrics::rates(before, &snap, now.duration_since(*at).as_secs_f64())
                    });
                    match rates {
                        Some(r) => f.history.push_back((
                            now,
                            [r.queries, r.errors, snap.connections_active, r.connections],
                        )),
                        // A counter went backwards: the server restarted.
                        None if f.last.is_some() => f.history.clear(),
                        None => {},
                    }
                    trim(&mut f.history, now);
                    let stopped: Vec<&str> = snap
                        .databases
                        .iter()
                        .filter(|(_, s)| *s)
                        .map(|(n, _)| n.as_str())
                        .collect();
                    let share = rates
                        .filter(|r| r.queries > 0.0)
                        .map(|r| r.errors / r.queries * 100.0);
                    let mut notes = Vec::new();
                    if !stopped.is_empty() {
                        notes.push(format!("stopped: {}", stopped.join(", ")));
                    }
                    if snap.backup_failures_total > 0.0 {
                        notes.push(format!(
                            "{} backups failed",
                            whole(snap.backup_failures_total)
                        ));
                    }
                    if let Some(p) = share.filter(|p| *p > ERROR_SHARE_ALERT) {
                        notes.push(format!("{p:.1} % of statements failed"));
                    }
                    f.state = if !stopped.is_empty() || snap.backup_failures_total > 0.0 {
                        "bad"
                    } else if notes.is_empty() {
                        "ok"
                    } else {
                        "warn"
                    }
                    .to_owned();
                    f.active = format!("{} open", whole(snap.connections_active));
                    f.qps = rates.map_or_else(
                        || "…".to_owned(),
                        |r| format!("{}/s", metrics::per_second(r.queries)),
                    );
                    f.eps = rates.map_or_else(
                        || "…".to_owned(),
                        |r| format!("{}/s", metrics::per_second(r.errors)),
                    );
                    f.note = if notes.is_empty() {
                        // The endpoint lists the databases open at the moment, not every one.
                        let open = snap.databases.len();
                        format!(
                            "{open} database{} open · {} statements",
                            if open == 1 { "" } else { "s" },
                            whole(snap.queries_total)
                        )
                    } else {
                        notes.join(" · ")
                    };
                    f.last = Some((now, snap));
                },
            }
        }
        self.monitor_fleet_publish(window);
        if window.global::<MonitorStore>().get_compare() {
            self.monitor_chart(window);
        }
    }

    /// The overview rows and the header's list, in the order of the saved servers.
    pub(super) fn monitor_fleet_publish(&self, window: &AppWindow) {
        let current = self.monitor_server();
        let fleet = self.fleet.borrow();
        let rows: Vec<MonServer> = self
            .store
            .borrow()
            .all()
            .map(|p| {
                let f = fleet.get(&p.id);
                let none = p.metrics.is_empty();
                MonServer {
                    id: i32::try_from(p.id).unwrap_or(-1),
                    name: p.name.as_str().into(),
                    env: p.environment.as_tag().into(),
                    state: if none {
                        "none".into()
                    } else {
                        f.map_or("loading", |f| f.state.as_str()).into()
                    },
                    active: f.map(|f| f.active.as_str()).unwrap_or_default().into(),
                    qps: f.map(|f| f.qps.as_str()).unwrap_or_default().into(),
                    eps: f.map(|f| f.eps.as_str()).unwrap_or_default().into(),
                    note: if none {
                        "start the server with --metrics-listen, then set it under Endpoint…".into()
                    } else {
                        f.map(|f| f.note.as_str()).unwrap_or_default().into()
                    },
                    current: Some(p.id) == current,
                }
            })
            .collect();
        let store = window.global::<MonitorStore>();
        // The header lists every server; the overview only those the filter lets through.
        store.set_server_names(ModelRc::new(VecModel::from(
            rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
        )));
        store.set_server_ids(ModelRc::new(VecModel::from(
            rows.iter().map(|r| r.id).collect::<Vec<_>>(),
        )));
        store.set_server_index(
            rows.iter()
                .position(|r| r.current)
                .and_then(|i| i32::try_from(i).ok())
                .unwrap_or(-1),
        );
        let (text, env, problems) = (
            store.get_filter_text(),
            store.get_filter_env(),
            store.get_filter_problems(),
        );
        let hosts: HashMap<i32, (String, String)> = self
            .store
            .borrow()
            .all()
            .map(|p| {
                (
                    i32::try_from(p.id).unwrap_or(-1),
                    (p.params.host.clone(), p.folder.clone()),
                )
            })
            .collect();
        let total = rows.len();
        let trouble = rows.iter().filter(|r| needs_attention(&r.state)).count();
        let shown: Vec<MonServer> = rows
            .into_iter()
            .filter(|r| {
                let (host, folder) = hosts.get(&r.id).cloned().unwrap_or_default();
                fleet_matches(
                    [r.name.as_str(), &host, &folder],
                    &r.env,
                    &r.state,
                    &text,
                    &env,
                    problems,
                )
            })
            .collect();
        let mut summary = if shown.len() == total {
            format!("{total} servers")
        } else {
            format!("{} of {total} shown", shown.len())
        };
        if trouble > 0 {
            summary.push_str(&format!(
                " · {trouble} need{} attention",
                if trouble == 1 { "s" } else { "" }
            ));
        }
        store.set_fleet_summary(summary.into());
        store.set_servers(ModelRc::new(VecModel::from(shown)));
    }

    /// Studio's own sessions to the watched server.
    pub(super) fn monitor_sessions(&self, window: &AppWindow) {
        let mut guard = self.monitor.borrow_mut();
        let Some(m) = guard.as_mut() else {
            return;
        };
        let list = crate::activity::of(m.server);
        m.sessions = list.iter().map(|(db, _)| db.clone()).collect();
        let rows: Vec<MonSession> = list
            .iter()
            .map(|(db, a)| {
                let secs = a.since.elapsed().as_secs_f64();
                let (state, label) = match (&a.sql, a.in_txn) {
                    (Some(_), _) => ("running", format!("Running {}", span(secs))),
                    (None, true) => ("txn", format!("In transaction, idle {}", span(secs))),
                    (None, false) => ("idle", format!("Idle {}", span(secs))),
                };
                MonSession {
                    database: db.as_str().into(),
                    state: state.into(),
                    label: label.into(),
                    sql: a
                        .sql
                        .as_deref()
                        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                        .unwrap_or_default()
                        .into(),
                }
            })
            .collect();
        window
            .global::<MonitorStore>()
            .set_sessions(ModelRc::new(VecModel::from(rows)));
    }

    /// Cancel the statement running on the session at `row`.
    pub(super) fn monitor_cancel(&self, window: &AppWindow, row: i32) {
        let Some((server, database)) = self.monitor.borrow().as_ref().and_then(|m| {
            usize::try_from(row)
                .ok()
                .and_then(|r| m.sessions.get(r))
                .map(|db| (m.server, db.clone()))
        }) else {
            return;
        };
        if let Some(target) = self.target_for(server, &database) {
            self.backend.cancel(&target);
            self.toast(
                window,
                &format!("Asked the server to cancel the statement on {database}"),
                false,
            );
        }
    }

    /// Read the server settings for the Settings panel.
    pub(super) fn monitor_settings(&self, window: &AppWindow) {
        let store = window.global::<MonitorStore>();
        let Some(server) = self.monitor.borrow().as_ref().map(|m| m.server) else {
            return;
        };
        let database = match self.target.borrow().as_ref() {
            Some((s, db)) if *s == server => db.clone(),
            _ => match self.store.borrow().get(server) {
                Some(p) => p.params.database.clone(),
                None => return,
            },
        };
        let Some(target) = self.target_for(server, &database) else {
            store.set_settings(ModelRc::new(VecModel::<MonSetting>::default()));
            store.set_settings_note("Connect to this server to read its settings.".into());
            return;
        };
        store.set_settings_note("Reading…".into());
        let weak = window.as_weak();
        self.backend.run(
            target,
            SETTINGS.iter().map(|s| format!("SHOW {s}")).collect(),
            Box::new(move |result| {
                on_ui(&weak, move |_, w| {
                    let store = w.global::<MonitorStore>();
                    let report = match result {
                        Ok(r) => r,
                        Err(e) => {
                            store.set_settings_note(e.into());
                            return;
                        },
                    };
                    let rows: Vec<MonSetting> = SETTINGS
                        .iter()
                        .zip(&report.statements)
                        .filter_map(|(name, s)| match &s.outcome {
                            StatementOutcome::Done { result, .. } => result
                                .rows
                                .first()
                                .and_then(|r| r.first().cloned().flatten())
                                .filter(|v| !v.is_empty())
                                .map(|v| MonSetting {
                                    name: (*name).into(),
                                    value: readable(&v).into(),
                                }),
                            StatementOutcome::Failed { .. } => None,
                        })
                        .collect();
                    store.set_settings_note(if rows.is_empty() {
                        "The server answered no settings.".into()
                    } else {
                        SharedString::new()
                    });
                    store.set_settings(ModelRc::new(VecModel::from(rows)));
                });
            }),
        );
    }

    /// Draw the activity chart from the history, for the chosen figure and window.
    /// The servers the chart sets side by side: those with an endpoint that the overview's
    /// filter lets through, at most one per series colour.
    fn compared(&self, window: &AppWindow) -> Vec<(u32, String)> {
        let store = window.global::<MonitorStore>();
        let (text, env, problems) = (
            store.get_filter_text(),
            store.get_filter_env(),
            store.get_filter_problems(),
        );
        let fleet = self.fleet.borrow();
        let found: Vec<(u32, String, String)> = self
            .store
            .borrow()
            .all()
            .filter(|p| !p.metrics.is_empty())
            .filter(|p| {
                let state = fleet.get(&p.id).map_or("loading", |f| f.state.as_str());
                fleet_matches(
                    [p.name.as_str(), &p.params.host, &p.folder],
                    p.environment.as_tag(),
                    state,
                    &text,
                    &env,
                    problems,
                )
            })
            .map(|p| (p.id, p.name.clone(), p.metrics.clone()))
            .collect();
        // In the order of the saved servers, so each keeps its colour whichever is watched.
        let mut picked: Vec<(u32, String)> =
            found.into_iter().map(|(id, name, _)| (id, name)).collect();
        picked.truncate(COMPARE_MAX);
        picked
    }

    /// Draw the activity chart from the history, for the chosen figure and window: the watched
    /// server alone, or every server the overview shows, one colour each.
    pub(super) fn monitor_chart(&self, window: &AppWindow) {
        let store = window.global::<MonitorStore>();
        let metric = usize::try_from(store.get_metric()).unwrap_or(0).min(3);
        let span = WINDOWS
            .get(usize::try_from(store.get_window()).unwrap_or(1))
            .copied()
            .unwrap_or(300.0);
        let take = |history: &VecDeque<(Instant, [f64; 4])>| -> Vec<(f64, f64)> {
            history
                .iter()
                .map(|(at, v)| (at.elapsed().as_secs_f64(), v[metric]))
                .filter(|(ago, _)| *ago <= span)
                .collect()
        };
        let show = |v: f64| {
            if metric == 2 {
                whole(v)
            } else {
                metrics::per_second(v)
            }
        };
        let compare = store.get_compare();
        let watched = self.monitor_server();
        let series: Vec<Line> = if compare {
            let fleet = self.fleet.borrow();
            self.compared(window)
                .into_iter()
                .map(|(id, name)| {
                    let points = fleet.get(&id).map(|f| take(&f.history)).unwrap_or_default();
                    (name, points, Some(id) == watched)
                })
                .collect()
        } else {
            let name = self
                .monitor_server()
                .and_then(|id| self.store.borrow().get(id).map(|p| p.name.clone()))
                .unwrap_or_default();
            let points = self
                .monitor
                .borrow()
                .as_ref()
                .map(|m| take(&m.history))
                .unwrap_or_default();
            vec![(name, points, true)]
        };
        let max = series
            .iter()
            .flat_map(|(_, p, _)| p.iter().map(|p| p.1))
            .fold(0.0, f64::max);
        let top = metrics::nice_top(max);
        store.set_chart_top(show(top).into());
        store.set_chart_mid(show(top / 2.0).into());
        let lines: Vec<MonLine> = series
            .iter()
            .enumerate()
            .map(|(i, (name, points, watched))| MonLine {
                name: name.as_str().into(),
                path: metrics::time_path(points, span, top, 1000.0, 200.0).into(),
                colour: i32::try_from(i).unwrap_or(0),
                watched: *watched,
                now: points
                    .last()
                    .map(|p| show(p.1))
                    .unwrap_or_else(|| "…".to_owned())
                    .into(),
            })
            .collect();
        store.set_chart_path(
            lines
                .first()
                .filter(|_| !compare)
                .map(|l| l.path.clone())
                .unwrap_or_default(),
        );
        store.set_chart_drawn(lines.iter().any(|l| !l.path.is_empty()));
        store.set_lines(ModelRc::new(VecModel::from(if compare {
            lines
        } else {
            Vec::new()
        })));
        store.set_chart_server(
            series
                .first()
                .filter(|_| !compare)
                .map(|(n, _, _)| n.as_str())
                .unwrap_or_default()
                .into(),
        );
        let values: Vec<f64> = series
            .first()
            .filter(|_| !compare)
            .map(|(_, p, _)| p.iter().map(|p| p.1).collect())
            .unwrap_or_default();
        #[allow(clippy::cast_precision_loss)]
        let stats = if values.is_empty() {
            String::new()
        } else {
            let min = values.iter().copied().fold(f64::INFINITY, f64::min);
            let avg = values.iter().sum::<f64>() / values.len() as f64;
            let now = values.last().copied().unwrap_or(0.0);
            format!(
                "min {} · avg {} · max {} · now {}",
                show(min),
                show(avg),
                show(max),
                show(now)
            )
        };
        store.set_chart_stats(stats.into());
    }

    pub(super) fn monitor_poll(&self, window: &AppWindow) {
        let url = {
            let mut guard = self.monitor.borrow_mut();
            let Some(m) = guard.as_mut() else {
                return;
            };
            if m.in_flight {
                return;
            }
            m.in_flight = true;
            m.last_poll = Some(Instant::now());
            m.url.clone()
        };
        let weak = window.as_weak();
        let started = Instant::now();
        let asked = url.clone();
        self.backend.scrape(
            url,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    c.monitor_scraped(w, &asked, started, result)
                });
            }),
        );
    }

    fn monitor_scraped(
        &self,
        window: &AppWindow,
        url: &str,
        started: Instant,
        result: Result<String, String>,
    ) {
        let mut guard = self.monitor.borrow_mut();
        let Some(m) = guard.as_mut().filter(|m| m.url == url) else {
            return;
        };
        m.in_flight = false;
        let latency = started.elapsed();
        let snapshot = match result {
            Ok(body) => {
                let samples = metrics::parse(&body);
                m.raw = samples
                    .iter()
                    .map(|s| {
                        let labels = s
                            .labels
                            .iter()
                            .map(|(k, v)| format!("{k}=\"{v}\""))
                            .collect::<Vec<_>>()
                            .join(",");
                        if labels.is_empty() {
                            format!("{} {}", s.name, s.value)
                        } else {
                            format!("{}{{{labels}}} {}", s.name, s.value)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let snap = Snapshot::from_samples(&samples);
                if snap.recognised {
                    Ok(snap)
                } else {
                    Err(format!(
                        "{url} answered, but not with NusaDB's metrics. Is it the \
                         --metrics-listen address?"
                    ))
                }
            },
            Err(message) => Err(message),
        };
        let snap = match snapshot {
            Ok(snap) => snap,
            Err(message) => {
                if m.last.is_none() {
                    window.set_mon_error(message.into());
                    window.set_mon_state("error".into());
                } else {
                    // Keep the last figures on screen and say they are stale.
                    window.set_mon_stale(true);
                    window.set_mon_updated(format!("last scrape failed: {message}").into());
                    let store = window.global::<MonitorStore>();
                    store.set_health("bad".into());
                    store.set_issues(ModelRc::new(VecModel::from(vec![SharedString::from(
                        format!("The metrics endpoint did not answer the last reading: {message}"),
                    )])));
                }
                return;
            },
        };
        let now = Instant::now();
        let rates = m.last.as_ref().and_then(|(at, before)| {
            metrics::rates(before, &snap, now.duration_since(*at).as_secs_f64())
        });
        if m.last.is_some() && rates.is_none() {
            // A counter went backwards: the server restarted, and old history means nothing.
            m.queries.clear();
            m.errors.clear();
            m.connections.clear();
            m.active.clear();
        }
        m.active.push(snap.connections_active);
        if let Some(r) = rates {
            m.queries.push(r.queries);
            m.errors.push(r.errors);
            m.connections.push(r.connections);
            m.history.push_back((
                now,
                [r.queries, r.errors, snap.connections_active, r.connections],
            ));
        } else if m.last.is_some() {
            m.history.clear();
        }
        trim(&mut m.history, now);
        let error_share = rates
            .filter(|r| r.queries > 0.0)
            .map(|r| r.errors / r.queries * 100.0);
        let tiles = vec![
            tile(
                "ACTIVE CONNECTIONS",
                whole(snap.connections_active),
                "",
                format!(
                    "{} accepted since start · Studio's own included",
                    whole(snap.connections_total)
                ),
                &m.active,
                false,
            ),
            tile(
                "STATEMENTS",
                rates.map_or("n/a".to_owned(), |r| metrics::per_second(r.queries)),
                "/s",
                format!("{} since start", whole(snap.queries_total)),
                &m.queries,
                false,
            ),
            tile(
                "ERRORS",
                rates.map_or("n/a".to_owned(), |r| metrics::per_second(r.errors)),
                "/s",
                error_share.map_or_else(
                    || format!("{} since start", whole(snap.query_errors_total)),
                    |p| format!("{p:.1}% of statements just now"),
                ),
                &m.errors,
                rates.is_some_and(|r| r.errors > 0.0),
            ),
            tile(
                "NEW CONNECTIONS",
                rates.map_or("n/a".to_owned(), |r| metrics::per_second(r.connections)),
                "/s",
                "connections opened".to_owned(),
                &m.connections,
                false,
            ),
        ];
        window.set_mon_tiles(ModelRc::new(VecModel::from(tiles)));
        let share = if snap.queries_total > 0.0 {
            format!(
                " ({:.2}%)",
                snap.query_errors_total / snap.queries_total * 100.0
            )
        } else {
            String::new()
        };
        window.set_mon_totals(
            format!(
                "Since the server started: {} connections · {} statements · {} errors{share}",
                whole(snap.connections_total),
                whole(snap.queries_total),
                whole(snap.query_errors_total)
            )
            .into(),
        );
        let dbs: Vec<MonDb> = snap
            .databases
            .iter()
            .map(|(name, stopped)| MonDb {
                name: name.as_str().into(),
                stopped: *stopped,
            })
            .collect();
        window.set_mon_databases(ModelRc::new(VecModel::from(dbs)));

        let mut detail = Vec::new();
        let (last, mut alert) = if snap.backup_last_success > 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let when = snap.backup_last_success as u64;
            detail.push(format!("took {:.1} s", snap.backup_last_duration));
            (
                format!("Last backup completed {}.", ago(unix_now(), when)),
                false,
            )
        } else {
            detail.push("Runs when the server has --backup-dir.".to_owned());
            (
                "No scheduled backup has completed since the server started.".to_owned(),
                false,
            )
        };
        if snap.backup_failures_total > 0.0 {
            alert = true;
            detail.insert(
                0,
                format!(
                    "{} scheduled backups failed. See the server log.",
                    whole(snap.backup_failures_total)
                ),
            );
        }
        if snap.archive_prune_failures_total > 0.0 {
            alert = true;
            detail.push(format!(
                "{} archive prunes failed.",
                whole(snap.archive_prune_failures_total)
            ));
        }
        window.set_mon_backup_last(last.into());
        window.set_mon_backup_detail(detail.join(" ").into());
        window.set_mon_backup_alert(alert);
        window.set_mon_updated(format!("answered in {} ms", latency.as_millis()).into());

        // Health: what needs a look, worst first.
        let mut bad = Vec::new();
        let mut warn = Vec::new();
        for (name, stopped) in &snap.databases {
            if *stopped {
                bad.push(format!(
                    "Database {name} stopped after a storage error and refuses every statement until the server restarts."
                ));
            }
        }
        if snap.backup_failures_total > 0.0 {
            bad.push(format!(
                "{} scheduled backups failed since the server started.",
                whole(snap.backup_failures_total)
            ));
        }
        if snap.archive_prune_failures_total > 0.0 {
            warn.push(format!(
                "{} archive prunes failed.",
                whole(snap.archive_prune_failures_total)
            ));
        }
        if let Some(p) = error_share.filter(|p| *p > ERROR_SHARE_ALERT) {
            warn.push(format!(
                "{p:.1} % of the statements in the last reading failed."
            ));
        }
        let store = window.global::<MonitorStore>();
        store.set_health(
            if !bad.is_empty() {
                "bad"
            } else if !warn.is_empty() {
                "warn"
            } else {
                "ok"
            }
            .into(),
        );
        bad.extend(warn);
        store.set_issues(ModelRc::new(VecModel::from(
            bad.into_iter().map(SharedString::from).collect::<Vec<_>>(),
        )));
        store.set_raw(m.raw.as_str().into());
        m.last = Some((now, snap));
        window.set_mon_error(SharedString::new());
        window.set_mon_stale(false);
        window.set_mon_state("ready".into());
        drop(guard);
        self.monitor_chart(window);
    }

    /// Read the prepared transactions of the database the navigator points at.
    pub(super) fn monitor_xacts(&self, window: &AppWindow) {
        let Some((server, database)) = self.target.borrow().clone() else {
            window.set_mon_xacts_database("none".into());
            window.set_mon_xacts_note(
                "Pick a database in the navigator to list its prepared transactions.".into(),
            );
            return;
        };
        let Some(target) = self.target_for(server, &database) else {
            return;
        };
        window.set_mon_xacts_database(database.as_str().into());
        if let Some(m) = self.monitor.borrow_mut().as_mut() {
            m.xacts_db = Some((server, database.clone()));
        }
        let weak = window.as_weak();
        self.backend.run(
            target,
            vec![
                "SELECT gid, prepared, owner, database FROM nusadb_prepared_xacts ORDER BY prepared"
                    .to_owned(),
            ],
            Box::new(move |result| on_ui(&weak, move |c, w| c.monitor_xacts_read(w, result))),
        );
    }

    fn monitor_xacts_read(&self, window: &AppWindow, result: Result<RunReport, String>) {
        let rows = match result
            .as_ref()
            .map(|r| r.statements.first().map(|s| &s.outcome))
        {
            Ok(Some(StatementOutcome::Done { result, .. })) => result.rows.clone(),
            Ok(Some(StatementOutcome::Failed { code, message })) => {
                window.set_mon_xacts(ModelRc::new(VecModel::from(Vec::<MonXact>::new())));
                window.set_mon_xacts_note(explain(code.as_deref(), message).into());
                return;
            },
            Ok(None) => Vec::new(),
            Err(message) => {
                window.set_mon_xacts_note(message.as_str().into());
                return;
            },
        };
        let cell =
            |r: &Vec<Option<String>>, i: usize| r.get(i).cloned().flatten().unwrap_or_default();
        let xacts: Vec<MonXact> = rows
            .iter()
            .map(|r| MonXact {
                gid: cell(r, 0).into(),
                prepared: cell(r, 1).into(),
                owner: cell(r, 2).into(),
                database: cell(r, 3).into(),
            })
            .collect();
        if let Some(m) = self.monitor.borrow_mut().as_mut() {
            m.xacts = rows.iter().map(|r| cell(r, 0)).collect();
        }
        window.set_mon_xacts_note("None waiting.".into());
        window.set_mon_xacts(ModelRc::new(VecModel::from(xacts)));
    }

    /// Ask before finishing a prepared transaction by hand.
    pub(super) fn monitor_xact(&self, window: &AppWindow, row: usize, action: &str) {
        let Some(gid) = self
            .monitor
            .borrow()
            .as_ref()
            .and_then(|m| m.xacts.get(row).cloned())
        else {
            return;
        };
        let verb = if action == "COMMIT" {
            "COMMIT"
        } else {
            "ROLLBACK"
        };
        let sql = format!("{verb} PREPARED '{}'", gid.replace('\'', "''"));
        self.ask(
            window,
            Pending::FinishPrepared(sql.clone()),
            if verb == "COMMIT" {
                "Commit this prepared transaction?"
            } else {
                "Roll back this prepared transaction?"
            },
            &[
                sql,
                "Do this only when its coordinator is gone: finishing it by hand can leave the \
                 other participants of the distributed transaction disagreeing with this one."
                    .to_owned(),
            ],
            if verb == "COMMIT" {
                "Commit"
            } else {
                "Roll back"
            },
        );
    }

    pub(super) fn monitor_finish(&self, window: &AppWindow, sql: String) {
        let Some((server, database)) = self.target.borrow().clone() else {
            return;
        };
        let Some(target) = self.target_for(server, &database) else {
            return;
        };
        let weak = window.as_weak();
        self.backend.run(
            target,
            vec![sql],
            Box::new(move |result| {
                on_ui(&weak, move |c, w| {
                    let failure = match &result {
                        Err(m) => Some(m.clone()),
                        Ok(r) => r.failure().map(|f| match &f.outcome {
                            StatementOutcome::Failed { code, message } => {
                                explain(code.as_deref(), message)
                            },
                            StatementOutcome::Done { .. } => String::new(),
                        }),
                    };
                    match failure {
                        Some(message) => c.toast(w, &message, true),
                        None => c.toast(w, "Prepared transaction finished", false),
                    }
                    c.monitor_xacts(w);
                });
            }),
        );
    }

    pub(super) fn monitor_edit_endpoint(&self, window: &AppWindow) {
        if let Some(server) = self.monitor_server() {
            self.edit_server(window, server);
            window.set_server_form_open(true);
        }
    }

    pub(super) fn monitor_retry(&self, window: &AppWindow) {
        self.monitor.replace(None);
        self.monitor_follow(window);
    }
}

#[cfg(test)]
mod tests {
    use super::{fleet_matches, readable};

    #[test]
    fn the_overview_filter_reads_text_environment_and_trouble() {
        let f = ["prod-jakarta", "10.0.0.5", "Production"];
        assert!(fleet_matches(f, "prod", "ok", "", "", false));
        assert!(fleet_matches(f, "prod", "ok", "JAKARTA", "", false));
        assert!(fleet_matches(f, "prod", "ok", "10.0.0", "prod", false));
        assert!(
            fleet_matches(f, "prod", "ok", "produc", "", false),
            "the folder counts"
        );
        assert!(!fleet_matches(f, "prod", "ok", "", "dev", false));
        assert!(
            !fleet_matches(f, "prod", "ok", "", "", true),
            "healthy is hidden"
        );
        assert!(fleet_matches(f, "prod", "down", "", "", true));
        assert!(
            !fleet_matches(f, "prod", "none", "", "", true),
            "no endpoint is no trouble"
        );
    }

    #[test]
    fn a_byte_count_setting_shows_its_size() {
        assert_eq!(readable("841327411B"), "802.4 MiB (841327411B)");
        assert_eq!(readable("UTF8"), "UTF8");
        assert_eq!(readable("0"), "0");
    }
}
