//! "Run SQL file…": a script straight from disk against a database, without opening it in the
//! editor. Meant for dumps and migrations too large to edit comfortably. Statements go to the
//! server in batches on the session's connection, so a transaction the file opens spans them;
//! progress, failures and a Stop button show in a dialog.

#[allow(clippy::wildcard_imports)]
use super::*;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Statements sent to the server at a time: progress moves and Stop answers between batches.
const BATCH: usize = 250;
/// Scripts larger than this open in the runner rather than the editor.
pub(super) const EDITOR_LIMIT: u64 = 512 * 1024;
/// Failures listed in the dialog; the count covers the rest.
const ERRORS_SHOWN: usize = 50;

#[derive(Debug)]
pub(super) struct ScriptRun {
    path: PathBuf,
    server: Option<u32>,
    database: String,
    statements: Vec<String>,
    bytes: u64,
    done: usize,
    ok: usize,
    failed: usize,
    errors: Vec<(usize, String, String)>,
    started: Option<Instant>,
    elapsed_ms: u128,
    running: bool,
    stop: bool,
    /// Stop was pressed (rather than an error stopping the run).
    stopped_by_user: bool,
    /// The session was left inside a transaction when the run ended, so it was rolled back.
    rolled_back: bool,
    txn: TxnState,
    /// "ready" | "running" | "done" | "stopped" | "failed"
    state: &'static str,
}

fn first_line(sql: &str) -> String {
    let line = sql
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("--"))
        .unwrap_or("");
    if line.chars().count() > 90 {
        format!("{}…", line.chars().take(89).collect::<String>())
    } else {
        line.to_owned()
    }
}

fn size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / 1024.0 / 1024.0)
    } else if b >= 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else {
        format!("{bytes} bytes")
    }
}

fn pick_script() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("NUSADB_STUDIO_SCRIPT_FILE") {
        return Some(PathBuf::from(path));
    }
    rfd::FileDialog::new()
        .set_title("Run SQL file")
        .add_filter("SQL", &["sql"])
        .add_filter("All files", &["*"])
        .pick_file()
}

impl Controller {
    /// "Run SQL file…" from the menu or the palette: pick a file, then the dialog.
    pub(super) fn script_pick(&self, window: &AppWindow, target: Option<(u32, String)>) {
        if let Some(path) = pick_script() {
            self.script_load(window, &path, target);
        }
    }

    /// Read and split the file, and show the dialog ready to run against `target` (or the
    /// editor's current database).
    pub(super) fn script_load(
        &self,
        window: &AppWindow,
        path: &Path,
        target: Option<(u32, String)>,
    ) {
        if self.script.borrow().as_ref().is_some_and(|s| s.running) {
            self.toast(window, "A script is still running.", true);
            return;
        }
        let text = match std::fs::read(path).map(String::from_utf8) {
            Ok(Ok(text)) => text,
            Ok(Err(_)) => {
                self.toast(window, "The file is not UTF-8 text.", true);
                return;
            },
            Err(e) => {
                self.toast(
                    window,
                    &format!("Could not open {}: {e}", path.display()),
                    true,
                );
                return;
            },
        };
        let statements = crate::sql_split::split_statements(&text);
        let (server, database) = match target.or_else(|| self.target.borrow().clone()) {
            Some((s, d)) => (Some(s), d),
            None => (None, String::new()),
        };
        self.script.replace(Some(ScriptRun {
            path: path.to_path_buf(),
            server,
            database,
            bytes: text.len() as u64,
            statements,
            done: 0,
            ok: 0,
            failed: 0,
            errors: Vec::new(),
            started: None,
            elapsed_ms: 0,
            running: false,
            stop: false,
            stopped_by_user: false,
            rolled_back: false,
            txn: TxnState::Idle,
            state: "ready",
        }));
        self.script_publish(window);
        window.set_script_open(true);
    }

    /// The dialog's Run.
    pub(super) fn script_start(&self, window: &AppWindow) {
        if self.txn.get() != TxnState::Idle {
            self.toast(
                window,
                "Commit or roll back the editor's open transaction first; the file runs on the same session.",
                true,
            );
            return;
        }
        let ready = {
            let mut guard = self.script.borrow_mut();
            let Some(s) = guard.as_mut() else {
                return;
            };
            if s.running || s.statements.is_empty() {
                return;
            }
            let Some(server) = s.server else {
                return;
            };
            s.done = 0;
            s.ok = 0;
            s.failed = 0;
            s.errors.clear();
            s.stop = false;
            s.stopped_by_user = false;
            s.rolled_back = false;
            s.running = true;
            s.state = "running";
            s.started = Some(Instant::now());
            (server, s.database.clone())
        };
        let production = self
            .store
            .borrow()
            .get(ready.0)
            .is_some_and(|p| p.environment == crate::model::Environment::Prod);
        if production {
            // A production server: say plainly what is about to happen, once.
            let (name, count) = {
                let s = self.script.borrow();
                let s = s.as_ref().expect("script");
                (file_label(&s.path), s.statements.len())
            };
            let server_name = self
                .store
                .borrow()
                .get(ready.0)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            if !self.script_confirmed.get() {
                if let Some(s) = self.script.borrow_mut().as_mut() {
                    s.running = false;
                    s.state = "ready";
                }
                self.ask(
                    window,
                    Pending::RunScript(ready.0, ready.1.clone()),
                    &format!("Run {name} on production?"),
                    &[format!(
                        "{} statements will run on {server_name} / {}, a production server. Changes are committed as the file says.",
                        group_thousands(count),
                        ready.1
                    )],
                    "Run on production",
                );
                return;
            }
        }
        self.script_confirmed.set(false);
        self.script_publish(window);
        self.script_batch(window);
    }

    /// The production question answered yes.
    pub(super) fn script_confirm(&self, window: &AppWindow) {
        self.script_confirmed.set(true);
        self.script_start(window);
    }

    fn script_batch(&self, window: &AppWindow) {
        let next = {
            let mut guard = self.script.borrow_mut();
            let Some(s) = guard.as_mut() else {
                return;
            };
            if s.stop || s.done >= s.statements.len() {
                // A transaction the file opened and never finished would hold the session
                // (and its locks): roll it back once.
                if s.txn != TxnState::Idle && !s.rolled_back {
                    s.rolled_back = true;
                    Some((
                        s.server.unwrap_or_default(),
                        s.database.clone(),
                        vec!["ROLLBACK".to_owned()],
                    ))
                } else {
                    s.running = false;
                    s.elapsed_ms = s.started.map_or(0, |t| t.elapsed().as_millis());
                    s.state = if s.stopped_by_user {
                        "stopped"
                    } else if s.failed > 0 {
                        "failed"
                    } else {
                        "done"
                    };
                    None
                }
            } else {
                let end = (s.done + BATCH).min(s.statements.len());
                Some((
                    s.server.unwrap_or_default(),
                    s.database.clone(),
                    s.statements[s.done..end].to_vec(),
                ))
            }
        };
        let Some((server, database, batch)) = next else {
            self.script_publish(window);
            self.refresh_tree(window);
            return;
        };
        let Some(target) = self.target_for(server, &database) else {
            if let Some(s) = self.script.borrow_mut().as_mut() {
                s.running = false;
                s.state = "failed";
                s.errors.push((
                    s.done,
                    String::new(),
                    "Not connected to the server.".to_owned(),
                ));
            }
            self.script_publish(window);
            return;
        };
        let weak = window.as_weak();
        self.backend.run(
            target,
            batch,
            Box::new(move |result| {
                on_ui(&weak, move |c, w| c.script_reply(w, result));
            }),
        );
    }

    fn script_reply(&self, window: &AppWindow, result: Result<RunReport, String>) {
        let more = {
            let mut guard = self.script.borrow_mut();
            let Some(s) = guard.as_mut() else {
                return;
            };
            if s.rolled_back && s.txn != TxnState::Idle {
                // The ROLLBACK's reply: nothing to count.
                s.txn = TxnState::Idle;
                drop(guard);
                self.script_batch(window);
                return;
            }
            match result {
                Err(e) => {
                    s.failed += 1;
                    s.errors.push((s.done, String::new(), e));
                    s.stop = true;
                },
                Ok(report) => {
                    s.txn = report.txn;
                    let sent = report.statements.len();
                    for (i, r) in report.statements.iter().enumerate() {
                        match &r.outcome {
                            StatementOutcome::Failed { message, .. } => {
                                s.failed += 1;
                                if s.errors.len() < ERRORS_SHOWN {
                                    s.errors.push((
                                        s.done + i,
                                        first_line(&r.sql),
                                        message.clone(),
                                    ));
                                }
                            },
                            StatementOutcome::Done { .. } => s.ok += 1,
                        }
                    }
                    s.done += sent;
                    // Stop on error is the driver's rule within a batch; it holds across them.
                    if s.failed > 0 && crate::prefs::stop_on_error() {
                        s.stop = true;
                    }
                },
            }
            s.elapsed_ms = s.started.map_or(0, |t| t.elapsed().as_millis());
            true
        };
        self.script_publish(window);
        if more {
            self.script_batch(window);
        }
    }

    pub(super) fn script_stop(&self, window: &AppWindow) {
        if let Some(s) = self.script.borrow_mut().as_mut()
            && s.running
        {
            s.stop = true;
            s.stopped_by_user = true;
        }
        self.script_publish(window);
    }

    pub(super) fn script_close(&self, window: &AppWindow) {
        if self.script.borrow().as_ref().is_some_and(|s| s.running) {
            return;
        }
        self.script.replace(None);
        window.set_script_open(false);
    }

    /// "Open in editor": the file in a tab instead, when it is small enough to edit.
    pub(super) fn script_edit(&self, window: &AppWindow) {
        let path = match self.script.borrow().as_ref() {
            Some(s) if !s.running => s.path.clone(),
            _ => return,
        };
        self.script.replace(None);
        window.set_script_open(false);
        self.open_in_editor(window, path);
    }

    fn script_publish(&self, window: &AppWindow) {
        let guard = self.script.borrow();
        let Some(s) = guard.as_ref() else {
            return;
        };
        window.set_script_name(file_label(&s.path).into());
        window.set_script_path(s.path.display().to_string().into());
        window.set_script_size(
            format!(
                "{} · {} statements",
                size(s.bytes),
                group_thousands(s.statements.len())
            )
            .into(),
        );
        let target = s.server.and_then(|id| {
            self.store.borrow().get(id).map(|p| {
                (
                    p.name.clone(),
                    p.environment == crate::model::Environment::Prod,
                )
            })
        });
        window.set_script_target(
            target
                .as_ref()
                .map(|(n, _)| format!("{n} / {}", s.database))
                .unwrap_or_default()
                .into(),
        );
        window.set_script_prod(target.is_some_and(|(_, p)| p));
        window.set_script_done(i32::try_from(s.done).unwrap_or(i32::MAX));
        window.set_script_total(i32::try_from(s.statements.len()).unwrap_or(i32::MAX));
        window.set_script_ok(i32::try_from(s.ok).unwrap_or(i32::MAX));
        window.set_script_failed(i32::try_from(s.failed).unwrap_or(i32::MAX));
        window.set_script_state(s.state.into());
        window.set_script_editable(s.bytes <= 8 * 1024 * 1024);
        window.set_script_elapsed(
            crate::backend::format_elapsed(std::time::Duration::from_millis(
                u64::try_from(s.elapsed_ms).unwrap_or(u64::MAX),
            ))
            .into(),
        );
        window.set_script_note(
            if s.rolled_back && !s.running {
                "The transaction the file opened was rolled back, so none of its changes were kept."
            } else {
                ""
            }
            .into(),
        );
        let errors: Vec<SharedString> = s
            .errors
            .iter()
            .map(|(i, sql, e)| {
                if sql.is_empty() {
                    e.as_str().into()
                } else {
                    format!("#{} {sql}\n{e}", i + 1).into()
                }
            })
            .collect();
        window.set_script_errors(ModelRc::new(VecModel::from(errors)));
    }
}

pub(super) fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}
