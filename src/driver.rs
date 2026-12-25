//! The driver-backed [`ConnectionProbe`] and [`Backend`], over the published `nusadb` crate.
//!
//! This is the adapter that fulfils the ports in [`crate::probe`] and [`crate::backend`]. It is the only module that
//! knows the wire client exists; the rest of Studio asks "is this server reachable?" and gets
//! an answer, with no idea that a socket was involved.
//!
//! The driver is async and Studio's event loop is not, so the probe owns a small Tokio runtime
//! on worker threads and answers from there. The port's report callback is `Send` for exactly
//! this reason — the controller marshals the outcome back onto the UI thread.

use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use nusadb::{
    AsyncConnection, CancelHandle, Config, Error, TlsConfig, TransactionStatus, TypeTag, Value,
};
use tokio::runtime::Runtime;

use crate::backend::{
    Backend, Catalog, ColumnDef, Constraint, DbObject, Dependency, IndexDef, ObjectInfo,
    ObjectKind, PolicyDef, Reference, Reply, ResultSet, RunReport, ServerInfo, StatementOutcome,
    StatementReport, Target, TriggerDef, TxnState, quote_ident,
};
use crate::model::ConnectionParams;
use crate::probe::{ConnectionProbe, ProbeOutcome, ProbeReport};
use crate::security::{Grant, Membership, Policy, Relation, Role, Security};

/// Rows a result keeps; 0 keeps every row, so only a LIMIT in the SQL cuts a result. The grid
/// draws only the rows in view, so a large result stays quick to show.
static ROW_CAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Set how many rows a result keeps (0: all of them).
pub fn set_row_cap(rows: usize) {
    ROW_CAP.store(rows, std::sync::atomic::Ordering::Relaxed);
}

/// How many rows a result keeps now (0: all of them).
#[must_use]
pub fn row_cap() -> usize {
    ROW_CAP.load(std::sync::atomic::Ordering::Relaxed)
}

/// The cap as a `take` count.
fn row_take() -> usize {
    match row_cap() {
        0 => usize::MAX,
        n => n,
    }
}

/// The session held for one `(server, database)` pair.
/// A kept session: the settings it was opened with, the connection, and when it was last used.
type Session = Arc<tokio::sync::Mutex<Option<(ConnectionParams, AsyncConnection, Instant)>>>;

/// A session idle this long is checked with a round trip before it is used again, so a server
/// restart or a dropped network shows up as a quiet reconnect rather than a failed statement.
const VALIDATE_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// Said when a session died with a transaction open: the server has rolled it back.
const LOST_TRANSACTION: &str = "The connection was lost, so the server rolled back the open \
     transaction. Studio reconnected; run the statements again.";
type SessionKey = (u32, String);

/// A probe that really connects, and the sessions Studio keeps open.
pub struct DriverProbe {
    runtime: Runtime,
    sessions: Arc<Mutex<HashMap<SessionKey, Session>>>,
    /// A second connection per server for the Monitor, so reading the server's sessions or
    /// cancelling one does not wait behind a statement on the user's own session.
    side: Arc<Mutex<HashMap<SessionKey, Session>>>,
    cancels: Arc<Mutex<HashMap<SessionKey, CancelHandle>>>,
    /// One listener task per database, told which channels to hold.
    listeners: Arc<Mutex<HashMap<SessionKey, tokio::sync::watch::Sender<Vec<String>>>>>,
}

impl std::fmt::Debug for DriverProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DriverProbe").finish_non_exhaustive()
    }
}

impl DriverProbe {
    /// Start the runtime the connection attempts will run on.
    ///
    /// # Errors
    ///
    /// Returns the I/O error if the runtime's threads cannot be created — the caller is
    /// expected to fall back to a probe that says so rather than to carry on silently.
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            // One worker is plenty: a connection test is almost entirely waiting on a socket,
            // and Studio never has many in flight.
            .worker_threads(2)
            .enable_io()
            .enable_time()
            .thread_name("nusadb-studio-driver")
            .build()?;
        Ok(Self {
            runtime,
            sessions: Arc::default(),
            side: Arc::default(),
            cancels: Arc::default(),
            listeners: Arc::default(),
        })
    }

    /// The session slot for `target`, created empty on first use.
    fn session(&self, target: &Target) -> Session {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            sessions
                .entry((target.server, target.database.clone()))
                .or_default(),
        )
    }

    /// Run `work` against the target's open connection, connecting first when needed.
    ///
    /// A connection is reopened when the saved parameters changed since it was made, or when
    /// the previous one broke — the user should never have to "reconnect" by hand after a
    /// network blip.
    fn with_connection<T, F>(&self, target: Target, reply: Reply<T>, work: F)
    where
        T: Send + 'static,
        F: for<'c> FnOnce(
                &'c mut AsyncConnection,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, String>> + Send + 'c>,
            > + Send
            + 'static,
    {
        let session = self.session(&target);
        self.with_slot(session, true, target, reply, work);
    }

    /// As [`Self::with_connection`], on the Monitor's side connection to the target.
    fn with_side_connection<T, F>(&self, target: Target, reply: Reply<T>, work: F)
    where
        T: Send + 'static,
        F: for<'c> FnOnce(
                &'c mut AsyncConnection,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, String>> + Send + 'c>,
            > + Send
            + 'static,
    {
        let session = {
            let mut side = self.side.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(
                side.entry((target.server, target.database.clone()))
                    .or_default(),
            )
        };
        self.with_slot(session, false, target, reply, work);
    }

    /// Run `work` on the connection in `session`; `primary` is the user's own session, whose
    /// cancel key Stop uses.
    fn with_slot<T, F>(
        &self,
        session: Session,
        primary: bool,
        target: Target,
        reply: Reply<T>,
        work: F,
    ) where
        T: Send + 'static,
        F: for<'c> FnOnce(
                &'c mut AsyncConnection,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, String>> + Send + 'c>,
            > + Send
            + 'static,
    {
        let cancels = Arc::clone(&self.cancels);
        self.runtime.spawn(async move {
            let mut slot = session.lock().await;
            let mut lost_transaction = false;
            let stale = match slot.as_mut() {
                Some((params, conn, used)) => {
                    if *params != target.params || conn.is_broken() {
                        true
                    } else if used.elapsed() >= VALIDATE_AFTER {
                        // An error that leaves the socket whole (a failed transaction) is
                        // the session's own state, kept as it is.
                        let in_transaction = conn.in_transaction();
                        let dead = conn.query("SELECT 1").await.is_err() && conn.is_broken();
                        lost_transaction = dead && in_transaction;
                        dead
                    } else {
                        false
                    }
                },
                None => true,
            };
            if stale {
                if let Some((_, old, _)) = slot.take() {
                    old.close().await;
                }
                let mut params = target.params.clone();
                params.database.clone_from(&target.database);
                let config = match build_config(&params) {
                    Ok(config) => config,
                    Err(message) => {
                        reply(Err(message));
                        return;
                    },
                };
                match AsyncConnection::connect_config(&config).await {
                    Ok(mut conn) => {
                        if let Err(message) = run_init_sql(&mut conn, &params.init_sql).await {
                            conn.close().await;
                            reply(Err(message));
                            return;
                        }
                        // The server holds a read-only connection to it too, so a function
                        // that writes is refused even when the statement calling it only
                        // reads. A server older than 0.1.0-beta.21 refuses the setting; the
                        // check made before each statement still holds there.
                        if params.read_only {
                            let _ = conn
                                .query("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY")
                                .await;
                        }
                        if primary {
                            cancels
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(
                                    (target.server, target.database.clone()),
                                    conn.cancel_handle(),
                                );
                        }
                        *slot = Some((target.params.clone(), conn, Instant::now()));
                    },
                    Err(error) => {
                        reply(Err(describe(&error)));
                        return;
                    },
                }
            }
            if lost_transaction {
                reply(Err(LOST_TRANSACTION.to_owned()));
                return;
            }
            let Some((_, conn, used)) = slot.as_mut() else {
                reply(Err("The session closed unexpectedly.".to_owned()));
                return;
            };
            let outcome = work(conn).await;
            *used = Instant::now();
            reply(outcome);
        });
    }
}

/// The profile's bootstrap statements, in order, on a fresh session. A failure names the
/// statement, so a typo in the connection settings is found where it was typed.
async fn run_init_sql(conn: &mut AsyncConnection, init_sql: &str) -> Result<(), String> {
    for sql in crate::sql_split::split_statements(init_sql) {
        if let Err(error) = conn.query(&sql).await {
            return Err(format!(
                "Init SQL failed at \"{sql}\": {}",
                describe_statement_error(&error)
            ));
        }
    }
    Ok(())
}

impl Backend for DriverProbe {
    fn server_info(&self, target: Target, reply: Reply<ServerInfo>) {
        self.with_connection(target, reply, |conn| {
            Box::pin(async move {
                let version = rows(conn, "SELECT version()", &[]).await?;
                let user = rows(conn, "SELECT current_user", &[])
                    .await
                    .map(|r| cell(r.first(), 0))
                    .unwrap_or_default();
                let databases =
                    rows(conn, "SELECT name FROM nusadb_databases ORDER BY name", &[]).await?;
                // Role attributes are a superuser catalog: reading it answers whether this role
                // is one, since no other role may.
                let superuser = match rows(conn, "SELECT 1 FROM nusadb_roles LIMIT 1", &[]).await {
                    Ok(_) => Some(true),
                    Err(e) if e.contains("42501") || e.contains("permission denied") => Some(false),
                    Err(_) => None,
                };
                Ok(ServerInfo {
                    version: cell(version.first(), 0),
                    databases: databases.iter().map(|r| cell(Some(r), 0)).collect(),
                    user,
                    superuser,
                })
            })
        });
    }

    fn catalog(&self, target: Target, reply: Reply<Catalog>) {
        self.with_connection(target, reply, |conn| {
            Box::pin(async move {
                let schemas = rows(
                    conn,
                    "SELECT schema_name FROM information_schema.schemata ORDER BY schema_name",
                    &[],
                )
                .await?;
                let mut catalog = Catalog {
                    schemas: schemas.iter().map(|r| cell(Some(r), 0)).collect(),
                    objects: Vec::new(),
                };
                let sources = [
                    (
                        "SELECT table_schema, table_name FROM information_schema.tables",
                        ObjectKind::Table,
                    ),
                    (
                        "SELECT table_schema, table_name FROM information_schema.views",
                        ObjectKind::View,
                    ),
                    (
                        "SELECT sequence_schema, sequence_name FROM information_schema.sequences",
                        ObjectKind::Sequence,
                    ),
                    (
                        "SELECT routine_schema, routine_name FROM information_schema.routines",
                        ObjectKind::Function,
                    ),
                ];
                for (sql, kind) in sources {
                    // A server that lacks one of these catalogs still lists the others.
                    let Ok(found) = rows(conn, sql, &[]).await else {
                        continue;
                    };
                    for row in found {
                        let (schema, name) = (cell(Some(&row), 0), cell(Some(&row), 1));
                        // information_schema.tables lists views too on some servers; keep
                        // each relation once, under its most specific kind.
                        if kind == ObjectKind::View {
                            catalog.objects.retain(|o| {
                                !(o.kind == ObjectKind::Table
                                    && o.schema == schema
                                    && o.name == name)
                            });
                        }
                        catalog.objects.push(DbObject { schema, name, kind });
                    }
                }
                // information_schema.tables marks a materialized view as one; an older server
                // listed it as a base table, and only its own catalog (readable by a superuser)
                // told them apart.
                if let Ok(matviews) = rows(
                    conn,
                    "SELECT table_schema, table_name FROM information_schema.tables \
                     WHERE table_type = 'MATERIALIZED VIEW'",
                    &[],
                )
                .await
                {
                    for row in matviews {
                        let (schema, name) = (cell(Some(&row), 0), cell(Some(&row), 1));
                        for o in &mut catalog.objects {
                            if o.kind == ObjectKind::Table && o.schema == schema && o.name == name {
                                o.kind = ObjectKind::MaterializedView;
                            }
                        }
                    }
                }
                if let Ok(matviews) = rows(conn, "SELECT name FROM nusadb_matviews", &[]).await {
                    for row in matviews {
                        let name = cell(Some(&row), 0);
                        for o in &mut catalog.objects {
                            if o.kind == ObjectKind::Table && o.name == name {
                                o.kind = ObjectKind::MaterializedView;
                            }
                        }
                    }
                }
                catalog
                    .objects
                    .sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
                catalog.objects.dedup();
                Ok(catalog)
            })
        });
    }

    fn describe(&self, target: Target, object: DbObject, reply: Reply<ObjectInfo>) {
        self.with_connection(target, reply, move |conn| {
            Box::pin(async move {
                let key = [object.schema.clone(), object.name.clone()];
                let mut info = ObjectInfo::default();
                if object.kind.has_rows() {
                    info.columns = rows(
                        conn,
                        "SELECT column_name, data_type, is_nullable, column_default, \
                         character_maximum_length, numeric_precision, numeric_scale \
                         FROM information_schema.columns \
                         WHERE table_schema = $1 AND table_name = $2 ORDER BY ordinal_position",
                        &key,
                    )
                    .await?
                    .iter()
                    .map(|r| ColumnDef {
                        name: cell(Some(r), 0),
                        type_spec: type_spec(
                            &cell(Some(r), 1),
                            &cell(Some(r), 4),
                            &cell(Some(r), 5),
                            &cell(Some(r), 6),
                        ),
                        data_type: cell(Some(r), 1),
                        nullable: cell(Some(r), 2) != "NO",
                        default: r.get(3).cloned().flatten(),
                        comment: None,
                    })
                    .collect();
                    describe_comments(conn, &object, &mut info).await;
                    if info.columns.is_empty() && object.kind != ObjectKind::Table {
                        result_columns(conn, &object, &mut info).await;
                    }
                }
                match object.kind {
                    ObjectKind::Table => {
                        // Each of these is a nicety: a catalog that cannot be read leaves its
                        // section empty and says so, instead of failing the whole description.
                        info.constraints = constraints(conn, &key).await.unwrap_or_default();
                        describe_indexes(conn, &key, &mut info).await;
                        describe_triggers(conn, &key, &mut info).await;
                        describe_policies(conn, &key, &mut info).await;
                        info.referenced_by = referenced_by(conn, &key).await;
                        describe_partitions(conn, &key, &mut info).await;
                        describe_stats(conn, &key, &mut info).await;
                        info.my_privileges = my_privileges(conn, &key).await;
                        info.used_by = used_by(conn, &object).await;
                        info.row_count = count_rows(conn, &object).await;
                    },
                    ObjectKind::View => {
                        info.row_count = count_rows(conn, &object).await;
                        info.definition = rows(
                            conn,
                            "SELECT view_definition FROM information_schema.views \
                             WHERE table_schema = $1 AND table_name = $2",
                            &key,
                        )
                        .await
                        .ok()
                        .and_then(|found| found.first().map(|r| cell(Some(r), 0)))
                        .filter(|d| !d.is_empty());
                        info.uses = uses(conn, &object, info.definition.as_deref()).await;
                        info.uses.extend(routines_called(conn, &object).await);
                        info.used_by = used_by(conn, &object).await;
                    },
                    ObjectKind::MaterializedView => {
                        info.row_count = count_rows(conn, &object).await;
                        match rows(
                            conn,
                            "SELECT def FROM nusadb_matviews WHERE name = $1",
                            &key[1..],
                        )
                        .await
                        {
                            Ok(found) => info.definition = found.first().map(|r| cell(Some(r), 0)),
                            Err(_) => info.notes.push(
                                "The query behind it is visible to a superuser only.".to_owned(),
                            ),
                        }
                        info.uses = uses(conn, &object, info.definition.as_deref()).await;
                        info.uses.extend(routines_called(conn, &object).await);
                        info.used_by = used_by(conn, &object).await;
                        describe_indexes(conn, &key, &mut info).await;
                    },
                    ObjectKind::Sequence => {
                        let found = rows(
                            conn,
                            "SELECT data_type, start_value, minimum_value, maximum_value, \
                             increment, cycle_option FROM information_schema.sequences \
                             WHERE sequence_schema = $1 AND sequence_name = $2",
                            &key,
                        )
                        .await?;
                        let row = found.first();
                        for (i, label) in
                            ["Type", "Start", "Minimum", "Maximum", "Increment", "Cycles"]
                                .iter()
                                .enumerate()
                        {
                            let value = cell(row, i);
                            if !value.is_empty() {
                                info.details.push(((*label).to_owned(), value));
                            }
                        }
                    },
                    ObjectKind::Function => {
                        let found = rows(
                            conn,
                            "SELECT routine_type, data_type, external_language \
                             FROM information_schema.routines \
                             WHERE routine_schema = $1 AND routine_name = $2",
                            &key,
                        )
                        .await?;
                        for row in &found {
                            info.details
                                .push(("Kind".to_owned(), cell(Some(row), 0).to_lowercase()));
                            let returns = cell(Some(row), 1);
                            if !returns.is_empty() {
                                info.details.push(("Returns".to_owned(), returns));
                            }
                            info.details
                                .push(("Language".to_owned(), cell(Some(row), 2).to_lowercase()));
                        }
                        if found.len() > 1 {
                            info.details
                                .push(("Overloads".to_owned(), found.len().to_string()));
                        }
                        info.used_by = routine_users(conn, &key, &object).await;
                        match routine_source(conn, &key).await {
                            Ok(Some((params, body))) => {
                                if !params.is_empty() {
                                    info.details.push(("Parameters".to_owned(), params));
                                }
                                info.definition = Some(body.trim().to_owned());
                            },
                            Ok(None) => {},
                            Err(_) => info
                                .notes
                                .push("The body is visible to a superuser only.".to_owned()),
                        }
                    },
                }
                Ok(info)
            })
        });
    }

    fn security(&self, target: Target, reply: Reply<Security>) {
        self.with_connection(target, reply, move |conn| {
            Box::pin(async move { load_security(conn).await })
        });
    }

    fn listen(&self, target: Target, channels: Vec<String>, sink: crate::backend::ListenSink) {
        let key = (target.server, target.database.clone());
        let mut listeners = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = listeners.get(&key)
            && tx.send(channels.clone()).is_ok()
        {
            return;
        }
        if channels.is_empty() {
            listeners.remove(&key);
            sink(crate::backend::ListenEvent::Listening(Vec::new()));
            return;
        }
        let (tx, rx) = tokio::sync::watch::channel(channels);
        listeners.insert(key.clone(), tx);
        let registry = Arc::clone(&self.listeners);
        self.runtime.spawn(async move {
            let outcome = listener(target, rx, &sink).await;
            registry
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
            if let Err(message) = outcome {
                sink(crate::backend::ListenEvent::Failed(message));
            }
        });
    }

    fn copy_in(&self, target: Target, sql: String, data: Vec<u8>, reply: Reply<u64>) {
        if target.params.read_only {
            reply(Err(READ_ONLY_REFUSAL.to_owned()));
            return;
        }
        self.with_connection(target, reply, move |conn| {
            Box::pin(async move {
                let mut source: &[u8] = &data;
                conn.copy_in(&sql, &mut source)
                    .await
                    .map_err(|e| describe_statement_error(&e))
            })
        });
    }

    fn schema_model(&self, target: Target, reply: Reply<crate::erd::Model>) {
        self.with_connection(target, reply, move |conn| {
            Box::pin(async move { load_model(conn).await })
        });
    }

    fn snapshot(&self, target: Target, reply: Reply<crate::compare::Snapshot>) {
        self.with_connection(target, reply, move |conn| {
            Box::pin(async move { load_snapshot(conn).await })
        });
    }

    fn fetch_rows(&self, target: Target, sql: String, limit: usize, reply: Reply<ResultSet>) {
        self.with_connection(target, reply, move |conn| {
            Box::pin(async move { load_rows(conn, &sql, limit).await })
        });
    }

    fn scrape(&self, url: String, reply: Reply<String>) {
        self.runtime.spawn(async move {
            reply(scrape(&url).await);
        });
    }

    fn run(&self, target: Target, statements: Vec<String>, reply: Reply<RunReport>) {
        let read_only = target.params.read_only;
        let (server, database) = (target.server, target.database.clone());
        self.with_connection(target, reply, move |conn| {
            Box::pin(async move {
                // Settings › Statement timeout, applied to the session before every script. A
                // session inside a failed transaction refuses it; the old value holds then.
                let timeout = crate::prefs::statement_timeout_ms();
                let _ = conn
                    .query(&format!("SET statement_timeout = {timeout}"))
                    .await;
                let mut reports = Vec::with_capacity(statements.len());
                crate::progress::start(statements.len());
                for sql in statements {
                    let started = Instant::now();
                    crate::activity::running(server, &database, &sql);
                    if read_only && !crate::risk::is_read(&sql) {
                        reports.push(StatementReport {
                            sql,
                            elapsed: started.elapsed(),
                            outcome: StatementOutcome::Failed {
                                code: None,
                                message: READ_ONLY_REFUSAL.to_owned(),
                            },
                        });
                        crate::progress::step();
                        if crate::prefs::stop_on_error() {
                            break;
                        }
                        continue;
                    }
                    let outcome = match conn.query(&sql).await {
                        Ok(result) => StatementOutcome::Done {
                            tag: result.tag.clone(),
                            result: ResultSet {
                                types: result.column_types.iter().map(|t| type_name(*t)).collect(),
                                columns: result.columns,
                                rows: result
                                    .rows
                                    .iter()
                                    .take(row_take())
                                    .map(|row| row.values().iter().map(render).collect())
                                    .collect(),
                            },
                        },
                        Err(error) => StatementOutcome::Failed {
                            code: error.code().map(str::to_owned),
                            message: describe_statement_error(&error),
                        },
                    };
                    let failed = matches!(outcome, StatementOutcome::Failed { .. });
                    crate::progress::step();
                    reports.push(StatementReport {
                        sql,
                        elapsed: started.elapsed(),
                        outcome,
                    });
                    // Settings decide whether the rest of the script still runs.
                    if failed && crate::prefs::stop_on_error() {
                        break;
                    }
                }
                let txn = match conn.transaction_status() {
                    TransactionStatus::InTransaction => TxnState::Active,
                    TransactionStatus::Failed => TxnState::Failed,
                    _ => TxnState::Idle,
                };
                crate::activity::idle(server, &database, txn != TxnState::Idle);
                Ok(RunReport {
                    statements: reports,
                    txn,
                })
            })
        });
    }

    fn export(
        &self,
        target: Target,
        sql: String,
        path: std::path::PathBuf,
        format: crate::export::Format,
        reply: Reply<usize>,
    ) {
        self.with_connection(target, reply, move |conn| {
            Box::pin(async move {
                let file = std::fs::File::create(&path)
                    .map_err(|e| format!("Cannot create {}: {e}", path.display()))?;
                let table = crate::export::table_from_path(&path);
                let mut stream = conn
                    .query_stream(&sql, &[])
                    .await
                    .map_err(|e| describe(&e))?;
                let columns = stream.columns().to_vec();
                let types = stream
                    .column_types()
                    .iter()
                    .map(|t| type_name(*t))
                    .collect();
                let mut writer = crate::export::Writer::new(
                    std::io::BufWriter::new(file),
                    format,
                    columns,
                    types,
                )
                .map_err(|e| e.to_string())?
                .with_table(table);
                while let Some(row) = stream.next().await {
                    let row = row.map_err(|e| describe(&e))?;
                    let values: Vec<Option<String>> = row.values().iter().map(render).collect();
                    writer.row(&values).map_err(|e| e.to_string())?;
                }
                writer.finish().map_err(|e| e.to_string())
            })
        });
    }

    fn cancel(&self, target: &Target) {
        let handle = self
            .cancels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(target.server, target.database.clone()))
            .cloned();
        if let Some(handle) = handle {
            // The cancel request is its own short-lived socket and blocks while it is sent.
            self.runtime.spawn_blocking(move || {
                drop(handle.cancel());
            });
        }
    }

    fn disconnect(&self, server: u32) {
        crate::activity::forget(server);
        let mut doomed: Vec<Session> = Vec::new();
        for map in [&self.sessions, &self.side] {
            let mut sessions = map.lock().unwrap_or_else(PoisonError::into_inner);
            let keys: Vec<SessionKey> =
                sessions.keys().filter(|k| k.0 == server).cloned().collect();
            doomed.extend(keys.iter().filter_map(|k| sessions.remove(k)));
        }
        self.cancels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|k, _| k.0 != server);
        self.runtime.spawn(async move {
            for session in doomed {
                if let Some((_, conn, _)) = session.lock().await.take() {
                    conn.close().await;
                }
            }
        });
    }

    fn server_sessions(
        &self,
        target: Target,
        reply: Reply<Option<Vec<crate::backend::ServerSession>>>,
    ) {
        self.with_side_connection(target, reply, |conn| Box::pin(read_server_sessions(conn)));
    }

    fn cancel_server_session(&self, target: Target, pid: i64, reply: Reply<bool>) {
        self.with_side_connection(target, reply, move |conn| {
            Box::pin(async move {
                let found =
                    rows(conn, &format!("SELECT nusadb_cancel_session({pid})"), &[]).await?;
                Ok(is_true(&cell(found.first(), 0)))
            })
        });
    }
}

/// The server's sessions, the reading session's own left out; `None` when the server has no
/// such list. A role that is not a superuser sees its own and those of roles it inherits.
async fn read_server_sessions(
    conn: &mut AsyncConnection,
) -> Result<Option<Vec<crate::backend::ServerSession>>, String> {
    let sql = "SELECT pid, user_name, database, client_addr, state, query, \
               EXTRACT(EPOCH FROM now() - query_start), \
               EXTRACT(EPOCH FROM now() - xact_start), \
               pid = nusadb_backend_pid() \
               FROM nusadb_sessions ORDER BY xact_start, query_start";
    match rows(conn, sql, &[]).await {
        Ok(found) => Ok(Some(
            found
                .iter()
                .filter(|r| !is_true(&cell(Some(r), 8)))
                .map(|r| crate::backend::ServerSession {
                    pid: cell(Some(r), 0).parse().unwrap_or(0),
                    user: cell(Some(r), 1),
                    database: cell(Some(r), 2),
                    client: cell(Some(r), 3),
                    state: cell(Some(r), 4),
                    query: cell(Some(r), 5),
                    query_secs: cell(Some(r), 6).parse().ok(),
                    xact_secs: cell(Some(r), 7).parse().ok(),
                })
                .collect(),
        )),
        // No such catalog yet: an older server.
        Err(e) if e.contains("42P01") || e.contains("does not exist") => Ok(None),
        Err(e) => Err(e),
    }
}

/// `count(*)` of a relation, or `None` when it cannot be counted.
async fn count_rows(conn: &mut AsyncConnection, object: &DbObject) -> Option<u64> {
    let sql = format!(
        "SELECT count(*) FROM {}.{}",
        quote_ident(&object.schema),
        quote_ident(&object.name)
    );
    rows(conn, &sql, &[])
        .await
        .ok()
        .and_then(|r| cell(r.first(), 0).parse().ok())
}

/// Table and column comments.
async fn describe_comments(conn: &mut AsyncConnection, object: &DbObject, info: &mut ObjectInfo) {
    let Ok(found) = rows(
        conn,
        "SELECT object_type, object_name, description FROM information_schema.nusadb_comments \
         WHERE object_schema = $1 AND table_name = $2",
        &[object.schema.clone(), object.name.clone()],
    )
    .await
    else {
        return;
    };
    for row in found {
        let (kind, name, text) = (
            cell(Some(&row), 0),
            cell(Some(&row), 1),
            cell(Some(&row), 2),
        );
        if kind == "COLUMN" {
            if let Some(column) = info.columns.iter_mut().find(|c| c.name == name) {
                column.comment = Some(text);
            }
        } else {
            info.comment = Some(text);
        }
    }
}

/// Indexes, grouped from `information_schema.statistics` (one row per indexed column).
async fn describe_indexes(conn: &mut AsyncConnection, key: &[String; 2], info: &mut ObjectInfo) {
    let Ok(found) = rows(
        conn,
        "SELECT index_name, non_unique, seq_in_index, column_name FROM information_schema.statistics \
         WHERE table_schema = $1 AND table_name = $2",
        key,
    )
    .await
    else {
        info.notes.push("Indexes could not be read.".to_owned());
        return;
    };
    let mut parts: Vec<(String, bool, i64, String)> = found
        .iter()
        .map(|r| {
            (
                cell(Some(r), 0),
                cell(Some(r), 1) == "0",
                cell(Some(r), 2).parse().unwrap_or(0),
                cell(Some(r), 3),
            )
        })
        .collect();
    parts.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
    for (name, unique, _, column) in parts {
        match info.indexes.iter_mut().find(|i| i.name == name) {
            Some(index) => index.columns.push(column),
            None => info.indexes.push(IndexDef {
                name,
                unique,
                columns: vec![column],
                method: String::new(),
                definition: None,
            }),
        }
    }
    // From 0.1.0-beta.22 each index also comes with its method and the statement that makes it
    // again, keys in order, expressions and WHERE included.
    if let Ok(found) = rows(
        conn,
        "SELECT name, \"unique\", method, definition FROM nusadb_indexes \
         WHERE schema = $1 AND \"table\" = $2",
        key,
    )
    .await
    {
        for row in &found {
            let [name, unique, method, definition] = [0, 1, 2, 3].map(|i| cell(Some(row), i));
            let definition = (!definition.is_empty()).then_some(definition);
            match info.indexes.iter_mut().find(|i| i.name == name) {
                Some(index) => {
                    index.method = method;
                    index.definition = definition;
                },
                // An index on expressions alone has no key column to list in statistics: its
                // keys are read from the statement instead.
                None => info.indexes.push(IndexDef {
                    name,
                    unique: is_true(&unique),
                    columns: definition
                        .as_deref()
                        .and_then(index_keys)
                        .into_iter()
                        .collect(),
                    method,
                    definition,
                }),
            }
        }
    }
}

/// The key list of a `CREATE INDEX … USING method (keys) …` statement: `lower(customer)`.
fn index_keys(definition: &str) -> Option<String> {
    let after = &definition[definition.find(" USING ")? + 7..];
    let open = after.find('(')?;
    let mut depth = 0;
    for (i, c) in after[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(after[open + 1..open + i].to_owned());
                }
            },
            _ => {},
        }
    }
    None
}

/// Column and schema grants (0.1.0-beta.22 on). `column_privileges` also lists, for every
/// column, a privilege granted on the whole table; those are already in the table matrix and are
/// left out, so only grants made on some columns remain.
async fn describe_other_grants(conn: &mut AsyncConnection, out: &mut Security) {
    use std::collections::BTreeMap;
    if let Ok(found) = rows(
        conn,
        "SELECT grantee, table_schema, table_name, column_name, privilege_type, is_grantable \
         FROM information_schema.column_privileges",
        &[],
    )
    .await
    {
        let mut by: BTreeMap<(String, String, String, String, bool), Vec<String>> = BTreeMap::new();
        for row in &found {
            let [grantee, schema, table, column, privilege, grantable] =
                [0, 1, 2, 3, 4, 5].map(|i| cell(Some(row), i));
            let on_table = crate::security::PRIVILEGES
                .iter()
                .position(|x| x.eq_ignore_ascii_case(&privilege))
                .is_some_and(|p| {
                    out.grants
                        .contains_key(&(grantee.clone(), schema.clone(), table.clone(), p))
                });
            if !on_table {
                by.entry((grantee, schema, table, privilege, grantable == "YES"))
                    .or_default()
                    .push(column);
            }
        }
        for ((grantee, schema, table, privilege, grantable), columns) in by {
            let option = if grantable { ", with grant option" } else { "" };
            out.other_grant_sql.push((
                schema.clone(),
                format!(
                    "GRANT {privilege} ({}) ON {}.{} TO {}{}",
                    columns
                        .iter()
                        .map(|c| quote_ident(c))
                        .collect::<Vec<_>>()
                        .join(", "),
                    quote_ident(&schema),
                    quote_ident(&table),
                    crate::security::grantee(&grantee),
                    if grantable { " WITH GRANT OPTION" } else { "" }
                ),
            ));
            out.other_grants.push((
                grantee,
                format!(
                    "{privilege} ({}) on {schema}.{table}{option}",
                    columns.join(", ")
                ),
            ));
        }
    }
    if let Ok(found) = rows(
        conn,
        "SELECT grantee, schema_name, privilege_type, is_grantable \
         FROM information_schema.schema_privileges",
        &[],
    )
    .await
    {
        for row in &found {
            let [grantee, schema, privilege, grantable] = [0, 1, 2, 3].map(|i| cell(Some(row), i));
            let option = if grantable == "YES" {
                ", with grant option"
            } else {
                ""
            };
            // Every database grants these to PUBLIC on its own: nothing to recreate.
            let built_in = grantee.eq_ignore_ascii_case(crate::security::PUBLIC)
                && schema == "public"
                && matches!(privilege.as_str(), "USAGE" | "CREATE");
            if !built_in {
                out.other_grant_sql.push((
                    schema.clone(),
                    format!(
                        "GRANT {privilege} ON SCHEMA {} TO {}{}",
                        quote_ident(&schema),
                        crate::security::grantee(&grantee),
                        if grantable == "YES" {
                            " WITH GRANT OPTION"
                        } else {
                            ""
                        }
                    ),
                ));
            }
            out.other_grants
                .push((grantee, format!("{privilege} on schema {schema}{option}")));
        }
    }
}

/// What the connected role may do with a table, from the grants that name it, `PUBLIC` or a
/// role it belongs to. `None` when none do: then the role owns the table or is a superuser, or
/// the server could not say, and the server itself decides.
async fn my_privileges(conn: &mut AsyncConnection, key: &[String; 2]) -> Option<Vec<String>> {
    let roles: Vec<String> = rows(
        conn,
        "SELECT role_name FROM information_schema.enabled_roles",
        &[],
    )
    .await
    .ok()?
    .iter()
    .map(|r| cell(Some(r), 0))
    .collect();
    let found = rows(
        conn,
        "SELECT grantee, privilege_type FROM information_schema.table_privileges \
         WHERE table_schema = $1 AND table_name = $2",
        key,
    )
    .await
    .ok()?;
    let mut mine: Vec<String> = found
        .iter()
        .filter(|r| {
            let grantee = cell(Some(r), 0);
            grantee.eq_ignore_ascii_case("public") || roles.contains(&grantee)
        })
        .map(|r| cell(Some(r), 1).to_uppercase())
        .collect();
    if mine.is_empty() {
        return None;
    }
    mine.sort();
    mine.dedup();
    Some(mine)
}

/// A table's or materialized view's estimated size, from `nusadb_table_stats` (0.1.0-beta.22 on).
async fn describe_stats(conn: &mut AsyncConnection, key: &[String; 2], info: &mut ObjectInfo) {
    let Ok(found) = rows(
        conn,
        "SELECT estimated_rows, analyzed_rows, size_bytes, changes_since_analyze \
         FROM nusadb_table_stats WHERE schema = $1 AND \"table\" = $2",
        key,
    )
    .await
    else {
        return;
    };
    let Some(row) = found.first() else {
        return;
    };
    let [estimated, analyzed, size, changes] = [0, 1, 2, 3].map(|i| cell(Some(row), i));
    let never = "not analyzed yet".to_owned();
    info.stats = vec![
        ("Estimated rows".to_owned(), estimated),
        (
            "Rows at last ANALYZE".to_owned(),
            if analyzed.is_empty() {
                never.clone()
            } else {
                analyzed
            },
        ),
        (
            "Size of live rows".to_owned(),
            size.parse::<u64>().map_or(never, bytes),
        ),
        ("Changes since ANALYZE".to_owned(), changes),
    ];
}

/// A byte count the way a person reads it: 8.0 KiB, 1.5 MiB.
#[allow(clippy::cast_precision_loss)]
pub(crate) fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} bytes")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

async fn describe_triggers(conn: &mut AsyncConnection, key: &[String; 2], info: &mut ObjectInfo) {
    match rows(
        conn,
        "SELECT name, timing, events, for_each, \"when\", action, enabled FROM nusadb_triggers \
         WHERE schema = $1 AND \"table\" = $2",
        key,
    )
    .await
    {
        Ok(found) => {
            info.triggers = found
                .iter()
                .map(|r| TriggerDef {
                    name: cell(Some(r), 0),
                    timing: cell(Some(r), 1),
                    events: cell(Some(r), 2),
                    for_each: cell(Some(r), 3),
                    condition: cell(Some(r), 4),
                    action: cell(Some(r), 5),
                    enabled: !is_false(&cell(Some(r), 6)),
                })
                .collect();
        },
        // 42P01: no trigger was ever created, so the catalog does not exist yet — that is
        // an empty list, not a missing one.
        Err(e) if e.contains("not found") || e.contains("42P01") => {},
        Err(_) => info
            .notes
            .push("Triggers are visible to a superuser only.".to_owned()),
    }
}

async fn describe_policies(conn: &mut AsyncConnection, key: &[String; 2], info: &mut ObjectInfo) {
    match rows(
        conn,
        "SELECT name, command, roles, \"using\", \"check\", permissive FROM nusadb_policies \
         WHERE schema = $1 AND \"table\" = $2",
        key,
    )
    .await
    {
        Ok(found) => {
            info.policies = found
                .iter()
                .map(|r| PolicyDef {
                    name: cell(Some(r), 0),
                    command: cell(Some(r), 1),
                    roles: cell(Some(r), 2),
                    using: cell(Some(r), 3),
                    check: cell(Some(r), 4),
                    permissive: !is_false(&cell(Some(r), 5)),
                })
                .collect();
        },
        Err(e) if e.contains("not found") || e.contains("42P01") => {},
        Err(_) => info
            .notes
            .push("Row-level security policies are visible to a superuser only.".to_owned()),
    }
}

/// A view's columns from the shape of its result. NusaDB's `information_schema.columns` does
/// not list a view's columns, so `SELECT * … LIMIT 0` is asked instead: it returns no rows,
/// only the column names and types.
async fn result_columns(conn: &mut AsyncConnection, object: &DbObject, info: &mut ObjectInfo) {
    let sql = format!(
        "SELECT * FROM {}.{} LIMIT 0",
        quote_ident(&object.schema),
        quote_ident(&object.name)
    );
    if let Ok(result) = conn.query(&sql).await {
        info.columns = result
            .columns
            .iter()
            .zip(result.column_types.iter())
            .map(|(name, tag)| ColumnDef {
                name: name.clone(),
                data_type: type_name(*tag),
                type_spec: type_name(*tag),
                nullable: true,
                default: None,
                comment: None,
            })
            .collect();
        info.notes.push(
            "Column types come from the view's result; NusaDB's information_schema.columns \
             does not list a view's columns."
                .to_owned(),
        );
    }
}

/// Tables, columns and foreign keys of the whole database, read in five catalog queries
/// rather than one description per table.
async fn load_model(conn: &mut AsyncConnection) -> Result<crate::erd::Model, String> {
    use crate::erd::{Column, ForeignKey, Model, Table};
    let tables = rows(
        conn,
        "SELECT table_schema, table_name FROM information_schema.tables \
         WHERE table_type = 'BASE TABLE' AND table_schema <> 'information_schema' \
         ORDER BY table_schema, table_name",
        &[],
    )
    .await?;
    // information_schema.tables reports a materialized view as a base table; it has no keys.
    let matviews: Vec<String> = rows(conn, "SELECT name FROM nusadb_matviews", &[])
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| cell(Some(r), 0))
        .collect();
    let columns = rows(
        conn,
        "SELECT table_schema, table_name, column_name, data_type, is_nullable, \
         character_maximum_length, numeric_precision, numeric_scale \
         FROM information_schema.columns WHERE table_schema <> 'information_schema' \
         ORDER BY table_schema, table_name, ordinal_position",
        &[],
    )
    .await?;
    let declared = rows(
        conn,
        "SELECT table_schema, table_name, constraint_name, constraint_type \
         FROM information_schema.table_constraints",
        &[],
    )
    .await?;
    let usage = rows(
        conn,
        "SELECT table_schema, constraint_name, column_name, ordinal_position \
         FROM information_schema.key_column_usage",
        &[],
    )
    .await?;
    let referential = rows(
        conn,
        "SELECT constraint_schema, constraint_name, unique_constraint_name \
         FROM information_schema.referential_constraints",
        &[],
    )
    .await
    .unwrap_or_default();

    let columns_of = |schema: &str, name: &str| -> Vec<String> {
        let mut cols: Vec<(i64, String)> = usage
            .iter()
            .filter(|r| cell(Some(r), 0) == schema && cell(Some(r), 1) == name)
            .map(|r| (cell(Some(r), 3).parse().unwrap_or(0), cell(Some(r), 2)))
            .collect();
        cols.sort();
        cols.into_iter().map(|(_, c)| c).collect()
    };
    let table_of = |schema: &str, constraint: &str| {
        declared
            .iter()
            .find(|d| cell(Some(d), 0) == schema && cell(Some(d), 2) == constraint)
            .map(|d| (cell(Some(d), 0), cell(Some(d), 1)))
    };

    let mut foreign_keys = Vec::new();
    for r in &referential {
        let (schema, name, target) = (cell(Some(r), 0), cell(Some(r), 1), cell(Some(r), 2));
        let (Some(from), Some(to)) = (table_of(&schema, &name), table_of(&schema, &target)) else {
            continue;
        };
        foreign_keys.push(ForeignKey {
            from_columns: columns_of(&schema, &name),
            to_columns: columns_of(&schema, &target),
            name,
            from,
            to,
        });
    }
    let keyed = |schema: &str, table: &str, column: &str, kind: &str| {
        declared.iter().any(|d| {
            cell(Some(d), 0) == schema
                && cell(Some(d), 1) == table
                && cell(Some(d), 3) == kind
                && columns_of(schema, &cell(Some(d), 2))
                    .iter()
                    .any(|c| c == column)
        })
    };

    let mut model = Model {
        tables: Vec::new(),
        foreign_keys,
    };
    for t in &tables {
        let (schema, name) = (cell(Some(t), 0), cell(Some(t), 1));
        if schema == "public" && matviews.contains(&name) {
            continue;
        }
        let cols = columns
            .iter()
            .filter(|c| cell(Some(c), 0) == schema && cell(Some(c), 1) == name)
            .map(|c| {
                let column = cell(Some(c), 2);
                let spec = type_spec(
                    &cell(Some(c), 3),
                    &cell(Some(c), 5),
                    &cell(Some(c), 6),
                    &cell(Some(c), 7),
                );
                Column {
                    primary: keyed(&schema, &name, &column, "PRIMARY KEY"),
                    foreign: keyed(&schema, &name, &column, "FOREIGN KEY"),
                    nullable: cell(Some(c), 4) != "NO",
                    data_type: short_type_name(&spec),
                    name: column,
                }
            })
            .collect();
        model.tables.push(Table {
            schema,
            name,
            columns: cols,
        });
    }
    Ok(model)
}

/// A routine's parameters ("a int, b text") and body, from the catalogs a superuser reads. A
/// server from 0.1.0-beta.21 on names each parameter's type and keeps a routine in its own
/// schema; an older one has the names alone, every routine in public.
async fn routine_source(
    conn: &mut AsyncConnection,
    key: &[String],
) -> Result<Option<(String, String)>, String> {
    let declared = declared_params(conn, key).await;
    let typed = rows(
        conn,
        "SELECT param_names, body, param_types FROM nusadb_functions \
         WHERE schema = $1 AND name = $2",
        key,
    )
    .await;
    match typed {
        Ok(found) if !found.is_empty() => {
            let row = found.first();
            if let Some(params) = declared {
                return Ok(Some((params, cell(row, 1))));
            }
            let names = cell(row, 0);
            let types = framed(&cell(row, 2));
            let params = names
                .split(',')
                .filter(|n| !n.is_empty())
                .enumerate()
                .map(|(i, name)| match types.get(i) {
                    Some(ty) => format!("{name} {}", ty.to_lowercase()),
                    None => name.to_owned(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(Some((params, cell(row, 1))));
        },
        Ok(_) => {
            // Not a function: a procedure, whose `params` hold each one's mode, name and type.
            if let Ok(found) = rows(
                conn,
                "SELECT params, body FROM nusadb_procedures WHERE schema = $1 AND name = $2",
                key,
            )
            .await
                && let Some(row) = found.first()
            {
                let params = declared.unwrap_or_else(|| procedure_params(&cell(Some(row), 0)));
                return Ok(Some((params, cell(Some(row), 1))));
            }
            return Ok(None);
        },
        Err(_) => {},
    }
    let found = rows(
        conn,
        "SELECT param_names, body FROM nusadb_functions WHERE name = $1",
        &key[1..],
    )
    .await?;
    Ok(found
        .first()
        .map(|row| (cell(Some(row), 0), cell(Some(row), 1))))
}

/// A routine's parameters as `information_schema.parameters` declares them (0.1.0-beta.22 on):
/// mode, name and full type, `OUT total numeric(10,2)`. `None` when the view is missing, the
/// routine has no rows there, or a parameter's type was not stored (an older release's routine).
async fn declared_params(conn: &mut AsyncConnection, key: &[String]) -> Option<String> {
    let found = rows(
        conn,
        "SELECT parameter_mode, parameter_name, data_type, character_maximum_length, \
         numeric_precision, numeric_scale FROM information_schema.parameters \
         WHERE specific_schema = $1 AND specific_name = $2 ORDER BY ordinal_position",
        key,
    )
    .await
    .ok()?;
    if found.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for row in &found {
        let [mode, name, data_type, length, precision, scale] =
            [0, 1, 2, 3, 4, 5].map(|i| cell(Some(row), i));
        if data_type.is_empty() {
            return None;
        }
        let mode = match mode.as_str() {
            "OUT" => "OUT ",
            "INOUT" => "INOUT ",
            _ => "",
        };
        out.push(format!(
            "{mode}{name} {}",
            type_spec(&data_type, &length, &precision, &scale)
        ));
    }
    Some(out.join(", "))
}

/// One `<length>:<text>` piece from the front of a catalog list, and what follows it.
fn take_framed(list: &str) -> Option<(&str, &str)> {
    let (len, tail) = list.split_once(':')?;
    let len = len.parse::<usize>().ok()?;
    Some((tail.get(..len)?, tail.get(len..)?))
}

/// The pieces of a catalog list written as `<length>:<text>` one after another, as
/// `nusadb_functions.param_types` holds them ("3:INT4:TEXT" is INT and TEXT).
fn framed(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = list;
    while let Some((piece, tail)) = take_framed(rest) {
        out.push(piece.to_owned());
        rest = tail;
    }
    out
}

/// A procedure's parameters from `nusadb_procedures.params`: each one a mode letter (`i`, `o`,
/// `b` for INOUT) then its name and its type, each framed as `framed` reads them.
fn procedure_params(list: &str) -> String {
    let mut out = Vec::new();
    let mut rest = list;
    while let Some(mode) = rest.chars().next() {
        let Some((name, tail)) = take_framed(&rest[mode.len_utf8()..]) else {
            break;
        };
        let Some((ty, tail)) = take_framed(tail) else {
            break;
        };
        let mode = match mode {
            'o' => "OUT ",
            'b' => "INOUT ",
            _ => "",
        };
        out.push(format!("{mode}{name} {}", ty.to_lowercase()));
        rest = tail;
    }
    out.join(", ")
}

/// Why a statement did not run on a read-only connection.
const READ_ONLY_REFUSAL: &str = "Not run: this connection is read-only (Edit server › Advanced). Only statements that read are allowed.";

/// Tables, columns, keys, indexes and views of the database, for schema compare.
async fn load_snapshot(conn: &mut AsyncConnection) -> Result<crate::compare::Snapshot, String> {
    use crate::compare::{
        SnapCheck, SnapColumn, SnapFk, SnapIndex, SnapKey, SnapRoutine, SnapSequence, SnapTable,
        SnapView, Snapshot,
    };
    let tables = rows(
        conn,
        "SELECT table_schema, table_name FROM information_schema.tables \
         WHERE table_type = 'BASE TABLE' AND table_schema <> 'information_schema' \
         ORDER BY table_schema, table_name",
        &[],
    )
    .await?;
    let matviews: Vec<String> = rows(conn, "SELECT name FROM nusadb_matviews", &[])
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| cell(Some(r), 0))
        .collect();
    let columns = rows(
        conn,
        "SELECT table_schema, table_name, column_name, data_type, is_nullable, \
         character_maximum_length, numeric_precision, numeric_scale, column_default \
         FROM information_schema.columns WHERE table_schema <> 'information_schema' \
         ORDER BY table_schema, table_name, ordinal_position",
        &[],
    )
    .await?;
    let declared = rows(
        conn,
        "SELECT table_schema, table_name, constraint_name, constraint_type \
         FROM information_schema.table_constraints",
        &[],
    )
    .await?;
    let usage = rows(
        conn,
        "SELECT table_schema, constraint_name, column_name, ordinal_position \
         FROM information_schema.key_column_usage",
        &[],
    )
    .await?;
    let referential = rows(
        conn,
        "SELECT constraint_schema, constraint_name, unique_constraint_schema, \
         unique_constraint_name, update_rule, delete_rule \
         FROM information_schema.referential_constraints",
        &[],
    )
    .await
    .unwrap_or_default();
    let stats = rows(
        conn,
        "SELECT table_schema, table_name, index_name, non_unique, seq_in_index, column_name \
         FROM information_schema.statistics WHERE table_schema <> 'information_schema'",
        &[],
    )
    .await
    .unwrap_or_default();
    let views = rows(
        conn,
        "SELECT table_schema, table_name, view_definition FROM information_schema.views \
         WHERE table_schema <> 'information_schema'",
        &[],
    )
    .await
    .unwrap_or_default();
    // Functions and procedures with their parameters (types from 0.1.0-beta.21 on).
    let routines = rows(
        conn,
        "SELECT routine_schema, routine_name, routine_type, data_type, external_language, \
         routine_definition FROM information_schema.routines \
         WHERE routine_schema <> 'information_schema'",
        &[],
    )
    .await
    .unwrap_or_default();
    let parameters = rows(
        conn,
        "SELECT specific_schema, specific_name, ordinal_position, parameter_mode, \
         parameter_name, data_type, character_maximum_length, numeric_precision, \
         numeric_scale FROM information_schema.parameters \
         WHERE specific_schema <> 'information_schema'",
        &[],
    )
    .await
    .unwrap_or_default();
    // Index definitions and partitions (0.1.0-beta.22 on); an older server has neither.
    let index_defs = rows(
        conn,
        "SELECT schema, \"table\", name, \"unique\", definition, \"constraint\" \
         FROM nusadb_indexes",
        &[],
    )
    .await
    .unwrap_or_default();
    let partitions = rows(
        conn,
        "SELECT parent_schema, parent, schema, partition, strategy, key, bound \
         FROM nusadb_table_partitions",
        &[],
    )
    .await
    .unwrap_or_default();
    let checks = rows(
        conn,
        "SELECT constraint_schema, constraint_name, check_clause \
         FROM information_schema.check_constraints",
        &[],
    )
    .await
    .unwrap_or_default();
    let sequences = rows(
        conn,
        "SELECT sequence_schema, sequence_name, start_value, increment, minimum_value, \
         maximum_value, cycle_option FROM information_schema.sequences",
        &[],
    )
    .await
    .unwrap_or_default();

    let columns_of = |schema: &str, name: &str| -> Vec<String> {
        let mut cols: Vec<(i64, String)> = usage
            .iter()
            .filter(|r| cell(Some(r), 0) == schema && cell(Some(r), 1) == name)
            .map(|r| (cell(Some(r), 3).parse().unwrap_or(0), cell(Some(r), 2)))
            .collect();
        cols.sort();
        cols.into_iter().map(|(_, c)| c).collect()
    };
    let table_of = |schema: &str, constraint: &str| {
        declared
            .iter()
            .find(|d| cell(Some(d), 0) == schema && cell(Some(d), 2) == constraint)
            .map(|d| cell(Some(d), 1))
    };
    let constraint_names: Vec<String> = declared.iter().map(|d| cell(Some(d), 2)).collect();

    let mut snap = Snapshot {
        schemas: rows(
            conn,
            "SELECT schema_name FROM information_schema.schemata \
             WHERE schema_name <> 'information_schema' ORDER BY schema_name",
            &[],
        )
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| cell(Some(r), 0))
        .collect(),
        ..Snapshot::default()
    };
    for t in &tables {
        let (schema, name) = (cell(Some(t), 0), cell(Some(t), 1));
        if schema == "public" && matviews.contains(&name) {
            continue;
        }
        let mut table = SnapTable {
            schema: schema.clone(),
            name: name.clone(),
            ..SnapTable::default()
        };
        table.columns = columns
            .iter()
            .filter(|c| cell(Some(c), 0) == schema && cell(Some(c), 1) == name)
            .map(|c| SnapColumn {
                name: cell(Some(c), 2),
                data_type: type_spec(
                    &cell(Some(c), 3),
                    &cell(Some(c), 5),
                    &cell(Some(c), 6),
                    &cell(Some(c), 7),
                ),
                nullable: cell(Some(c), 4) != "NO",
                default: c.get(8).cloned().flatten().filter(|d| !d.trim().is_empty()),
            })
            .collect();
        for d in declared
            .iter()
            .filter(|d| cell(Some(d), 0) == schema && cell(Some(d), 1) == name)
        {
            let key = SnapKey {
                name: cell(Some(d), 2),
                columns: columns_of(&schema, &cell(Some(d), 2)),
            };
            match cell(Some(d), 3).as_str() {
                "PRIMARY KEY" => table.primary_key = Some(key),
                "UNIQUE" => table.uniques.push(key),
                "CHECK" => {
                    if let Some(c) = checks
                        .iter()
                        .find(|c| cell(Some(c), 0) == schema && cell(Some(c), 1) == key.name)
                    {
                        table.checks.push(SnapCheck {
                            clause: cell(Some(c), 2),
                            name: key.name,
                        });
                    }
                },
                _ => {},
            }
        }
        for r in referential.iter().filter(|r| cell(Some(r), 0) == schema) {
            let fk_name = cell(Some(r), 1);
            if table_of(&schema, &fk_name).as_deref() != Some(name.as_str()) {
                continue;
            }
            let ref_schema = Some(cell(Some(r), 2))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| schema.clone());
            let target = cell(Some(r), 3);
            let Some(ref_table) = table_of(&ref_schema, &target) else {
                continue;
            };
            table.foreign_keys.push(SnapFk {
                columns: columns_of(&schema, &fk_name),
                ref_table: format!("{ref_schema}.{ref_table}"),
                ref_columns: columns_of(&ref_schema, &target),
                on_update: cell(Some(r), 4),
                on_delete: cell(Some(r), 5),
                name: fk_name,
            });
        }
        let mut parts: Vec<(String, bool, i64, String)> = stats
            .iter()
            .filter(|r| cell(Some(r), 0) == schema && cell(Some(r), 1) == name)
            .filter(|r| !constraint_names.contains(&cell(Some(r), 2)))
            .map(|r| {
                (
                    cell(Some(r), 2),
                    cell(Some(r), 3) == "0",
                    cell(Some(r), 4).parse().unwrap_or(0),
                    cell(Some(r), 5),
                )
            })
            .collect();
        parts.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
        for (ix, unique, _, column) in parts {
            match table.indexes.iter_mut().find(|i| i.name == ix) {
                Some(index) => index.columns.push(column),
                None => table.indexes.push(SnapIndex {
                    name: ix,
                    unique,
                    columns: vec![column],
                    hnsw: None,
                    definition: None,
                }),
            }
        }
        // The catalog's definitions keep DESC, expressions and WHERE; an expression index is
        // only found here.
        for r in index_defs
            .iter()
            .filter(|r| cell(Some(r), 0) == schema && cell(Some(r), 1) == name)
            .filter(|r| cell(Some(r), 5).is_empty())
        {
            let (ix, definition) = (cell(Some(r), 2), cell(Some(r), 4));
            if constraint_names.contains(&ix) || definition.is_empty() {
                continue;
            }
            match table.indexes.iter_mut().find(|i| i.name == ix) {
                Some(index) => index.definition = Some(definition),
                None => table.indexes.push(SnapIndex {
                    name: ix,
                    unique: is_true(&cell(Some(r), 3)),
                    columns: Vec::new(),
                    hnsw: None,
                    definition: Some(definition),
                }),
            }
        }
        for p in &partitions {
            if cell(Some(p), 0) == schema && cell(Some(p), 1) == name {
                let (strategy, key) = (cell(Some(p), 4), cell(Some(p), 5));
                if !strategy.is_empty() && !key.is_empty() {
                    table.partition_by = Some(format!("{strategy} ({key})"));
                }
            }
            if cell(Some(p), 2) == schema && cell(Some(p), 3) == name {
                let bound = cell(Some(p), 6);
                if !bound.is_empty() {
                    table.partition_of = Some((cell(Some(p), 0), cell(Some(p), 1), bound));
                }
            }
        }
        snap.tables.push(table);
    }
    // The default maximum is left out, so a sequence made without one compares equal.
    snap.sequences = sequences
        .iter()
        .map(|q| SnapSequence {
            schema: cell(Some(q), 0),
            name: cell(Some(q), 1),
            start: cell(Some(q), 2),
            increment: cell(Some(q), 3),
            min: cell(Some(q), 4),
            max: Some(cell(Some(q), 5))
                .filter(|m| m != "9223372036854775807")
                .unwrap_or_default(),
            cycle: cell(Some(q), 6) == "YES",
        })
        .collect();
    snap.routines = routines
        .iter()
        .map(|r| {
            let (schema, name) = (cell(Some(r), 0), cell(Some(r), 1));
            let mut params: Vec<(i64, String)> = parameters
                .iter()
                .filter(|p| cell(Some(p), 0) == schema && cell(Some(p), 1) == name)
                .map(|p| {
                    let [mode, pname, data_type, length, precision, scale] =
                        [3, 4, 5, 6, 7, 8].map(|i| cell(Some(p), i));
                    let mode = match mode.as_str() {
                        "OUT" => "OUT ",
                        "INOUT" => "INOUT ",
                        _ => "",
                    };
                    (
                        cell(Some(p), 2).parse().unwrap_or(0),
                        format!(
                            "{mode}{pname} {}",
                            type_spec(&data_type, &length, &precision, &scale)
                        ),
                    )
                })
                .collect();
            params.sort();
            SnapRoutine {
                procedure: cell(Some(r), 2).eq_ignore_ascii_case("PROCEDURE"),
                params: params
                    .into_iter()
                    .map(|(_, p)| p)
                    .collect::<Vec<_>>()
                    .join(", "),
                returns: cell(Some(r), 3),
                language: Some(cell(Some(r), 4))
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| "SQL".to_owned()),
                body: cell(Some(r), 5),
                schema,
                name,
            }
        })
        .collect();
    snap.views = views
        .iter()
        .map(|v| SnapView {
            schema: cell(Some(v), 0),
            name: cell(Some(v), 1),
            definition: cell(Some(v), 2),
        })
        .collect();
    // An older catalog says `vector` without the dimension; the values tell it, so a
    // CREATE TABLE written from the snapshot declares `vector(n)`.
    for table in &mut snap.tables {
        let name = format!(
            "{}.{}",
            quote_ident(&table.schema),
            quote_ident(&table.name)
        );
        for column in table.columns.iter_mut().filter(|c| c.data_type == "vector") {
            let sql = format!(
                "SELECT max(vector_dims({})) FROM {name}",
                quote_ident(&column.name)
            );
            if let Ok(found) = rows(conn, &sql, &[]).await
                && let Some(dims) = found
                    .first()
                    .map(|r| cell(Some(r), 0))
                    .filter(|d| !d.is_empty())
            {
                column.data_type = format!("vector({dims})");
            }
        }
        // Nor does it say an index is HNSW, or for which metric: EXPLAIN of a
        // nearest-neighbour query per metric names the index that answers it.
        let vectors: Vec<(String, usize)> = table
            .columns
            .iter()
            .filter_map(|c| {
                c.data_type
                    .strip_prefix("vector(")
                    .and_then(|d| d.trim_end_matches(')').parse().ok())
                    .map(|d| (c.name.clone(), d))
            })
            .collect();
        for index in &mut table.indexes {
            let [column] = index.columns.as_slice() else {
                continue;
            };
            let Some((_, dims)) = vectors.iter().find(|(c, _)| c == column) else {
                continue;
            };
            let probe = format!("'[{}1]'", "0,".repeat(dims.saturating_sub(1)));
            for metric in crate::vector::Metric::ALL {
                let sql = format!(
                    "EXPLAIN SELECT 1 FROM {name} ORDER BY {} {} {probe} LIMIT 1",
                    quote_ident(column),
                    metric.operator()
                );
                let Ok(plan) = rows(conn, &sql, &[]).await else {
                    continue;
                };
                let lines: Vec<String> = plan.iter().map(|r| cell(Some(r), 0)).collect();
                if let crate::vector::Plan::Index {
                    name: used,
                    opclass,
                } = crate::vector::read_plan(&lines)
                    && used == index.name
                {
                    index.hnsw = Some(opclass);
                    break;
                }
            }
        }
    }
    Ok(snap)
}

/// Every row of `sql` (up to `limit`), with its column names, for data compare.
async fn load_rows(
    conn: &mut AsyncConnection,
    sql: &str,
    limit: usize,
) -> Result<ResultSet, String> {
    let result = conn
        .query(sql)
        .await
        .map_err(|e| describe_statement_error(&e))?;
    if result.rows.len() > limit {
        return Err(format!(
            "The table holds more than {} rows; compare a filtered part of it.",
            crate::backend::group_thousands(limit)
        ));
    }
    Ok(ResultSet {
        types: result.column_types.iter().map(|t| type_name(*t)).collect(),
        columns: result.columns,
        rows: result
            .rows
            .iter()
            .map(|row| row.values().iter().map(render).collect())
            .collect(),
    })
}

/// A compact type name for a diagram box: `int`, `timestamptz`, `varchar(80)`.
fn short_type_name(spec: &str) -> String {
    match spec {
        "integer" => "int",
        "bigint" => "int8",
        "smallint" => "int2",
        "boolean" => "bool",
        "double precision" => "float8",
        "real" => "float4",
        "timestamp with time zone" => "timestamptz",
        "timestamp without time zone" => "timestamp",
        "time with time zone" => "timetz",
        "time without time zone" => "time",
        other => other,
    }
    .to_owned()
}

/// The listener loop: its own connection, `LISTEN`/`UNLISTEN` as the wanted set changes, and
/// every notification handed to `sink`. Ends (closing the connection) when the set is empty.
async fn listener(
    target: Target,
    mut wanted: tokio::sync::watch::Receiver<Vec<String>>,
    sink: &crate::backend::ListenSink,
) -> Result<(), String> {
    use crate::backend::ListenEvent;
    let mut params = target.params.clone();
    params.database.clone_from(&target.database);
    let config = build_config(&params)?;
    let mut conn = tokio::time::timeout(
        crate::prefs::connect_timeout(),
        AsyncConnection::connect_config(&config),
    )
    .await
    .map_err(|_| "The listener could not connect in time".to_owned())?
    .map_err(|e| describe(&e))?;
    let mut held: Vec<String> = Vec::new();
    loop {
        let want = wanted.borrow_and_update().clone();
        if want.is_empty() {
            let _ = conn.query("UNLISTEN *").await;
            conn.close().await;
            sink(ListenEvent::Listening(Vec::new()));
            return Ok(());
        }
        if want != held {
            for gone in held.iter().filter(|c| !want.contains(c)) {
                conn.query(&format!("UNLISTEN {}", quote_ident(gone)))
                    .await
                    .map_err(|e| describe_statement_error(&e))?;
            }
            for new in want.iter().filter(|c| !held.contains(c)) {
                conn.query(&format!("LISTEN {}", quote_ident(new)))
                    .await
                    .map_err(|e| describe_statement_error(&e))?;
            }
            held = want;
            sink(ListenEvent::Listening(held.clone()));
        }
        // The driver's own timeout never cuts a frame in half; cancelling the poll from outside
        // could, so a change of channels is picked up between polls instead (within 500 ms).
        match conn
            .poll_notification(Some(Duration::from_millis(500)))
            .await
        {
            Ok(Some(n)) => sink(ListenEvent::Notification {
                channel: n.channel,
                payload: n.payload,
                pid: n.pid,
            }),
            Ok(None) => {},
            Err(e) => {
                return Err(format!(
                    "The listener's connection failed: {}",
                    describe(&e)
                ));
            },
        }
        if wanted.has_changed().is_err() {
            // Nobody can change the set any more: stop listening.
            conn.close().await;
            return Ok(());
        }
    }
}

/// The largest metrics body read; NusaDB's is about 1.5 KiB.
const MAX_SCRAPE_BYTES: u64 = 1 << 20;

/// One plain HTTP/1.1 GET of the metrics endpoint. The endpoint is unauthenticated plain HTTP
/// (`docs/deployment.md`, *Metrics*), answers with `Content-Length` and closes, so a minimal
/// client is all it needs; chunked bodies are decoded too in case a proxy sits in between.
async fn scrape(url: &str) -> Result<String, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (host, port, path) = crate::metrics::split_url(url)
        .ok_or_else(|| format!("{url} is not an http://host:port address"))?;
    let connect = tokio::net::TcpStream::connect((host.as_str(), port));
    let mut stream = tokio::time::timeout(Duration::from_secs(3), connect)
        .await
        .map_err(|_| format!("No answer from {host}:{port} within 3s"))?
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::ConnectionRefused => format!(
                "Nothing is listening on {host}:{port} . Was the server started with --metrics-listen?"
            ),
            _ => format!("Could not reach {host}:{port}: {e}"),
        })?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: text/plain\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| format!("Could not send the request: {e}"))?;
    let mut raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        (&mut stream).take(MAX_SCRAPE_BYTES).read_to_end(&mut raw),
    )
    .await
    .map_err(|_| "The metrics endpoint did not finish answering within 5s".to_owned())?
    .map_err(|e| format!("Could not read the answer: {e}"))?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or("The metrics endpoint did not answer in HTTP")?;
    let status = head.lines().next().unwrap_or_default();
    if !status
        .split_whitespace()
        .nth(1)
        .is_some_and(|code| code == "200")
    {
        return Err(format!("The metrics endpoint answered “{status}”"));
    }
    let chunked = head
        .lines()
        .any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.contains("chunked"));
    Ok(if chunked {
        dechunk(body)
    } else {
        body.to_owned()
    })
}

/// Decode a chunked HTTP body.
fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size, tail)) = rest.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.split(';').next().unwrap_or("").trim(), 16) else {
            break;
        };
        if n == 0 || tail.len() < n {
            break;
        }
        out.push_str(&tail[..n]);
        rest = tail[n..].trim_start_matches("\r\n");
    }
    out
}

/// Whether an error is "this catalog has never been written to": NusaDB answers `42P01` for a
/// `nusadb_*` catalog until its first row, which means "empty", not "missing".
fn never_written(error: &str) -> bool {
    error.contains("42P01") || error.contains("not found")
}

/// Everything the Security view shows for one database. Roles, RLS state and policies come from
/// superuser-only catalogs; memberships and grants from `information_schema`, which every role
/// may read. What cannot be read is left empty and said so in `notes`.
async fn load_security(conn: &mut AsyncConnection) -> Result<Security, String> {
    let mut out = Security {
        roles_readable: true,
        rls_readable: true,
        ..Security::default()
    };
    match rows(
        conn,
        "SELECT name, superuser, login, createdb, createrole, inherit FROM nusadb_roles \
         ORDER BY name",
        &[],
    )
    .await
    {
        Ok(found) => {
            let on = |r: &Vec<Option<String>>, i| is_true(&cell(Some(r), i));
            out.roles = found
                .iter()
                .map(|r| Role {
                    name: cell(Some(r), 0),
                    superuser: on(r, 1),
                    login: on(r, 2),
                    createdb: on(r, 3),
                    createrole: on(r, 4),
                    inherit: on(r, 5),
                    exists: true,
                })
                .collect();
        },
        Err(e) if never_written(&e) => {},
        Err(_) => {
            out.roles_readable = false;
            out.notes.push(
                "Role attributes are in nusadb_roles, which only a superuser may read: roles \
                 are listed by name, read-only."
                    .to_owned(),
            );
        },
    }

    for r in rows(
        conn,
        "SELECT role_name, grantee, is_grantable FROM information_schema.applicable_roles",
        &[],
    )
    .await
    .unwrap_or_default()
    {
        out.members.insert(Membership {
            role: cell(Some(&r), 0),
            member: cell(Some(&r), 1),
            admin: cell(Some(&r), 2) == "YES",
        });
    }

    out.relations = rows(
        conn,
        "SELECT table_schema, table_name, table_type FROM information_schema.tables \
         WHERE table_schema <> 'information_schema' ORDER BY table_schema, table_name",
        &[],
    )
    .await?
    .iter()
    .map(|r| Relation {
        schema: cell(Some(r), 0),
        name: cell(Some(r), 1),
        view: cell(Some(r), 2).contains("VIEW"),
    })
    .collect();

    // information_schema.tables reports a materialized view as a table; it takes grants but
    // not row-level security, so it is marked to keep it out of the RLS list.
    if let Ok(found) = rows(conn, "SELECT name FROM nusadb_matviews", &[]).await {
        for r in found {
            let name = cell(Some(&r), 0);
            for rel in out.relations.iter_mut().filter(|x| x.name == name) {
                rel.view = true;
            }
        }
    }

    for r in rows(
        conn,
        "SELECT grantee, table_schema, table_name, privilege_type, is_grantable \
         FROM information_schema.table_privileges",
        &[],
    )
    .await?
    {
        let privilege = cell(Some(&r), 3);
        let Some(p) = crate::security::PRIVILEGES
            .iter()
            .position(|x| x.eq_ignore_ascii_case(&privilege))
        else {
            continue;
        };
        let grant = if cell(Some(&r), 4) == "YES" {
            Grant::WithGrantOption
        } else {
            Grant::Granted
        };
        out.grants.insert(
            (cell(Some(&r), 0), cell(Some(&r), 1), cell(Some(&r), 2), p),
            grant,
        );
    }
    describe_other_grants(conn, &mut out).await;

    // Names that hold a grant or a membership but are not in the role list (a non-superuser
    // view, or a grant to PUBLIC) still need a row in the matrix.
    let mut names: std::collections::BTreeSet<String> =
        out.grants.keys().map(|k| k.0.clone()).collect();
    for m in &out.members {
        names.insert(m.role.clone());
        names.insert(m.member.clone());
    }
    for name in names {
        if name != crate::security::PUBLIC && !out.roles.iter().any(|r| r.name == name) {
            let mut role = Role::new(&name);
            role.exists = true;
            out.roles.push(role);
        }
    }

    match rows(conn, "SELECT schema, \"table\" FROM nusadb_rls", &[]).await {
        Ok(found) => {
            out.rls = found
                .iter()
                .map(|r| (cell(Some(r), 0), cell(Some(r), 1)))
                .collect();
        },
        Err(e) if never_written(&e) => {},
        Err(_) => out.rls_readable = false,
    }
    match rows(
        conn,
        "SELECT schema, \"table\", name, command, roles, \"using\", \"check\", permissive \
         FROM nusadb_policies ORDER BY schema, \"table\", name",
        &[],
    )
    .await
    {
        Ok(found) => {
            out.policies = found
                .iter()
                .map(|r| Policy {
                    schema: cell(Some(r), 0),
                    table: cell(Some(r), 1),
                    name: cell(Some(r), 2),
                    command: cell(Some(r), 3).to_uppercase(),
                    roles: cell(Some(r), 4).replace(',', ", "),
                    using: cell(Some(r), 5),
                    check: cell(Some(r), 6),
                    permissive: !is_false(&cell(Some(r), 7)),
                    original: Some(cell(Some(r), 2)),
                })
                .collect();
        },
        Err(e) if never_written(&e) => {},
        Err(_) => out.rls_readable = false,
    }
    if !out.rls_readable {
        out.policies.clear();
        out.notes
            .push("Row-level security is visible to superusers only.".to_owned());
    }
    Ok(out)
}

/// Run `sql` with text parameters and return its rows rendered as text.
async fn rows(
    conn: &mut AsyncConnection,
    sql: &str,
    params: &[String],
) -> Result<Vec<Vec<Option<String>>>, String> {
    let result = if params.is_empty() {
        conn.query(sql).await
    } else {
        let bound: Vec<&str> = params.iter().map(String::as_str).collect();
        let refs: Vec<&(dyn nusadb::ToSql + Sync)> = bound
            .iter()
            .map(|p| p as &(dyn nusadb::ToSql + Sync))
            .collect();
        let plain: Vec<&dyn nusadb::ToSql> =
            refs.iter().map(|p| *p as &dyn nusadb::ToSql).collect();
        conn.query_params(sql, &plain).await
    }
    .map_err(|e| describe(&e))?;
    Ok(result
        .rows
        .iter()
        .map(|row| row.values().iter().map(render).collect())
        .collect())
}

/// Column `i` of `row` as text; empty for NULL or a missing row.
fn cell(row: Option<&Vec<Option<String>>>, i: usize) -> String {
    row.and_then(|r| r.get(i).cloned().flatten())
        .unwrap_or_default()
}

/// Whether `sql` names `name` as a whole word (any case, optionally quoted).
fn mentions(sql: &str, name: &str) -> bool {
    let hay = sql.to_lowercase();
    let needle = name.to_lowercase();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    hay.match_indices(&needle).any(|(at, _)| {
        let before = hay[..at].chars().next_back();
        let after = hay[at + needle.len()..].chars().next();
        !before.is_some_and(word) && !after.is_some_and(word)
    })
}

/// Foreign keys of other tables (in the same schema) that point at this one.
async fn referenced_by(conn: &mut AsyncConnection, key: &[String; 2]) -> Vec<Reference> {
    let Ok(declared) = rows(
        conn,
        "SELECT constraint_name, table_name FROM information_schema.table_constraints \
         WHERE table_schema = $1",
        &key[..1],
    )
    .await
    else {
        return Vec::new();
    };
    let referential = rows(
        conn,
        "SELECT constraint_name, unique_constraint_name \
         FROM information_schema.referential_constraints WHERE constraint_schema = $1",
        &key[..1],
    )
    .await
    .unwrap_or_default();
    let usage = rows(
        conn,
        "SELECT constraint_name, column_name, ordinal_position \
         FROM information_schema.key_column_usage WHERE table_schema = $1",
        &key[..1],
    )
    .await
    .unwrap_or_default();
    let table_of = |constraint: &str| {
        declared
            .iter()
            .find(|d| cell(Some(d), 0) == constraint)
            .map(|d| cell(Some(d), 1))
    };
    let mut out: Vec<Reference> = referential
        .iter()
        .filter(|r| table_of(&cell(Some(r), 1)).as_deref() == Some(key[1].as_str()))
        .filter_map(|r| {
            let constraint = cell(Some(r), 0);
            let table = table_of(&constraint)?;
            let mut cols: Vec<(i64, String)> = usage
                .iter()
                .filter(|u| cell(Some(u), 0) == constraint)
                .map(|u| (cell(Some(u), 2).parse().unwrap_or(0), cell(Some(u), 1)))
                .collect();
            cols.sort();
            Some(Reference {
                table,
                constraint,
                columns: cols.into_iter().map(|(_, c)| c).collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.table.cmp(&b.table).then(a.constraint.cmp(&b.constraint)));
    out
}

/// A partitioned table's key and partitions with their bounds, from `nusadb_table_partitions`
/// (0.1.0-beta.22 on), else from the stored form in `nusadb_partitions`, which has no bounds.
async fn describe_partitions(conn: &mut AsyncConnection, key: &[String; 2], info: &mut ObjectInfo) {
    if let Ok(found) = rows(
        conn,
        "SELECT strategy, \"key\", schema, partition, bound FROM nusadb_table_partitions \
         WHERE parent_schema = $1 AND parent = $2",
        key,
    )
    .await
    {
        for row in &found {
            let [strategy, by, schema, partition, bound] =
                [0, 1, 2, 3, 4].map(|i| cell(Some(row), i));
            info.partition_key = Some(format!("{strategy} ({by})"));
            let name = if schema == key[0] {
                partition
            } else {
                format!("{schema}.{partition}")
            };
            info.partitions.push((name, bound));
        }
        info.partitions.sort();
        return;
    }
    let name = &key[1];
    let Ok(found) = rows(
        conn,
        "SELECT role, \"table\", aux, kind FROM nusadb_partitions",
        &[],
    )
    .await
    else {
        return;
    };
    for row in &found {
        let (role, table, aux, kind) = (
            cell(Some(row), 0),
            cell(Some(row), 1),
            cell(Some(row), 2),
            cell(Some(row), 3),
        );
        if role == "parent" && &table == name {
            info.partition_key = Some(format!("{kind} ({aux})"));
        } else if role == "part" && &aux == name {
            info.partitions.push((table, String::new()));
        }
    }
    info.partitions.sort();
}

/// Rows of `information_schema.view_table_usage` (0.1.0-beta.22 on) as dependencies, each object
/// told apart as a table, view or materialized view; `None` on an older server.
async fn view_usage(
    conn: &mut AsyncConnection,
    sql: &str,
    object: &DbObject,
) -> Option<Vec<Dependency>> {
    let found = rows(conn, sql, &[object.schema.clone(), object.name.clone()])
        .await
        .ok()?;
    let pairs = |found: Vec<Vec<Option<String>>>| -> Vec<(String, String)> {
        found
            .iter()
            .map(|r| (cell(Some(r), 0), cell(Some(r), 1)))
            .collect()
    };
    let views = rows(
        conn,
        "SELECT table_schema, table_name FROM information_schema.views",
        &[],
    )
    .await
    .map(pairs)
    .unwrap_or_default();
    let matviews = rows(conn, "SELECT schema, name FROM nusadb_matviews", &[])
        .await
        .map(pairs)
        .unwrap_or_default();
    let mut out: Vec<Dependency> = found
        .iter()
        .map(|row| {
            let (schema, name) = (cell(Some(row), 0), cell(Some(row), 1));
            let pair = (schema.clone(), name.clone());
            let kind = if views.contains(&pair) {
                ObjectKind::View
            } else if matviews.contains(&pair) {
                ObjectKind::MaterializedView
            } else {
                ObjectKind::Table
            };
            Dependency {
                kind,
                schema,
                name,
                via: String::new(),
            }
        })
        .collect();
    out.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
    out.dedup();
    Some(out)
}

/// Views, materialized views and functions whose SQL names `object`. From 0.1.0-beta.22 the
/// views come exactly from `information_schema.view_table_usage`, in any schema; materialized
/// views and function bodies are still found by name, since no catalog records what they read.
async fn used_by(conn: &mut AsyncConnection, object: &DbObject) -> Vec<Dependency> {
    let exact = view_usage(
        conn,
        "SELECT view_schema, view_name FROM information_schema.view_table_usage \
         WHERE table_schema = $1 AND table_name = $2",
        object,
    )
    .await;
    let mut out: Vec<Dependency> = exact
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|d| Dependency {
            kind: ObjectKind::View,
            ..d
        })
        .collect();
    let sources = [
        (
            ObjectKind::View,
            "SELECT table_name, view_definition FROM information_schema.views",
        ),
        (
            ObjectKind::MaterializedView,
            "SELECT name, def FROM nusadb_matviews",
        ),
        (
            ObjectKind::Function,
            "SELECT name, body FROM nusadb_functions",
        ),
    ];
    for (kind, sql) in sources {
        if kind == ObjectKind::View && exact.is_some() {
            continue;
        }
        let Ok(found) = rows(conn, sql, &[]).await else {
            continue;
        };
        for row in &found {
            let name = cell(Some(row), 0);
            if name == object.name && kind == object.kind {
                continue;
            }
            if mentions(&cell(Some(row), 1), &object.name)
                && !out
                    .iter()
                    .any(|d: &Dependency| d.kind == kind && d.name == name)
            {
                out.push(Dependency {
                    kind,
                    schema: object.schema.clone(),
                    name,
                    via: String::new(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// What calls a routine. A server from 0.1.0-beta.21 on records it in `nusadb_dependencies`:
/// views and materialized views, and the defaults, checks, indexes, triggers and policies of
/// tables, each listed under its table. An older server is read the way views are: by finding the
/// routine's name in each definition.
async fn routine_users(
    conn: &mut AsyncConnection,
    key: &[String],
    object: &DbObject,
) -> Vec<Dependency> {
    let Ok(found) = rows(
        conn,
        "SELECT kind, schema, relation, name FROM nusadb_dependencies \
         WHERE routine_schema = $1 AND routine_name = $2",
        key,
    )
    .await
    else {
        return used_by(conn, object).await;
    };
    let mut out: Vec<Dependency> = found
        .iter()
        .map(|row| {
            let [kind, schema, relation, name] = [0, 1, 2, 3].map(|i| cell(Some(row), i));
            // A view's schema comes back empty (finding 41); views are made in public.
            let schema = if schema.is_empty() {
                "public".to_owned()
            } else {
                schema
            };
            match kind.as_str() {
                "view" | "materialized view" => Dependency {
                    kind: if kind == "view" {
                        ObjectKind::View
                    } else {
                        ObjectKind::MaterializedView
                    },
                    schema,
                    name,
                    via: String::new(),
                },
                _ => Dependency {
                    kind: ObjectKind::Table,
                    schema,
                    name: relation,
                    via: format!("{kind} {name}"),
                },
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.via.cmp(&b.via)));
    out.dedup();
    out
}

/// The functions a view's or materialized view's query calls, from `nusadb_dependencies` (0.1.0-beta.21
/// on; nothing on an older server).
async fn routines_called(conn: &mut AsyncConnection, object: &DbObject) -> Vec<Dependency> {
    let kind = if object.kind == ObjectKind::View {
        "view"
    } else {
        "materialized view"
    };
    let Ok(found) = rows(
        conn,
        "SELECT routine_schema, routine_name FROM nusadb_dependencies \
         WHERE kind = $1 AND name = $2",
        &[kind.to_owned(), object.name.clone()],
    )
    .await
    else {
        return Vec::new();
    };
    let mut out: Vec<Dependency> = found
        .iter()
        .map(|row| Dependency {
            kind: ObjectKind::Function,
            schema: cell(Some(row), 0),
            name: cell(Some(row), 1),
            via: String::new(),
        })
        .collect();
    out.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
    out.dedup();
    out
}

/// Tables, views and materialized views a view's query names.
async fn uses(
    conn: &mut AsyncConnection,
    object: &DbObject,
    definition: Option<&str>,
) -> Vec<Dependency> {
    if object.kind == ObjectKind::View
        && let Some(found) = view_usage(
            conn,
            "SELECT table_schema, table_name FROM information_schema.view_table_usage \
             WHERE view_schema = $1 AND view_name = $2",
            object,
        )
        .await
    {
        return found;
    }
    let Some(definition) = definition else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Ok(found) = rows(
        conn,
        "SELECT table_name, table_type FROM information_schema.tables WHERE table_schema = $1",
        std::slice::from_ref(&object.schema),
    )
    .await
    {
        for row in &found {
            let name = cell(Some(row), 0);
            let kind = if cell(Some(row), 1) == "VIEW" {
                ObjectKind::View
            } else {
                ObjectKind::Table
            };
            if name != object.name && mentions(definition, &name) {
                out.push(Dependency {
                    kind,
                    schema: object.schema.clone(),
                    name,
                    via: String::new(),
                });
            }
        }
    }
    if let Ok(found) = rows(conn, "SELECT name FROM nusadb_matviews", &[]).await {
        for row in &found {
            let name = cell(Some(row), 0);
            if name != object.name
                && mentions(definition, &name)
                && !out.iter().any(|d: &Dependency| d.name == name)
            {
                out.push(Dependency {
                    kind: ObjectKind::MaterializedView,
                    schema: object.schema.clone(),
                    name,
                    via: String::new(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The constraints of one table, foreign keys resolved to the table and columns they point at.
async fn constraints(
    conn: &mut AsyncConnection,
    key: &[String; 2],
) -> Result<Vec<Constraint>, String> {
    let declared = rows(
        conn,
        "SELECT constraint_name, constraint_type FROM information_schema.table_constraints \
         WHERE table_schema = $1 AND table_name = $2",
        key,
    )
    .await?;
    let usage = rows(
        conn,
        "SELECT constraint_name, column_name, ordinal_position, table_name \
         FROM information_schema.key_column_usage WHERE table_schema = $1",
        &key[..1],
    )
    .await?;
    let all_declared = rows(
        conn,
        "SELECT constraint_name, table_name FROM information_schema.table_constraints \
         WHERE table_schema = $1",
        &key[..1],
    )
    .await?;
    let checks = rows(
        conn,
        "SELECT constraint_name, check_clause FROM information_schema.check_constraints \
         WHERE constraint_schema = $1",
        &key[..1],
    )
    .await
    .unwrap_or_default();
    let referential = rows(
        conn,
        "SELECT constraint_name, unique_constraint_name, update_rule, delete_rule \
         FROM information_schema.referential_constraints WHERE constraint_schema = $1",
        &key[..1],
    )
    .await
    .unwrap_or_default();

    let columns_of = |name: &str| -> Vec<String> {
        let mut cols: Vec<(i64, String)> = usage
            .iter()
            .filter(|r| cell(Some(r), 0) == name)
            .map(|r| (cell(Some(r), 2).parse().unwrap_or(0), cell(Some(r), 1)))
            .collect();
        cols.sort();
        cols.into_iter().map(|(_, c)| c).collect()
    };

    let mut out: Vec<Constraint> = declared
        .iter()
        .map(|row| {
            let name = cell(Some(row), 0);
            let kind = cell(Some(row), 1);
            let fk = referential.iter().find(|r| cell(Some(r), 0) == name);
            let references = fk.map(|r| {
                let target = cell(Some(r), 1);
                let table = all_declared
                    .iter()
                    .find(|d| cell(Some(d), 0) == target)
                    .map(|d| cell(Some(d), 1))
                    .unwrap_or_default();
                (table, columns_of(&target))
            });
            Constraint {
                columns: columns_of(&name),
                references,
                on_update: fk.map(|r| cell(Some(r), 2)).filter(|v| !v.is_empty()),
                on_delete: fk.map(|r| cell(Some(r), 3)).filter(|v| !v.is_empty()),
                check: checks
                    .iter()
                    .find(|r| cell(Some(r), 0) == name)
                    .map(|r| cell(Some(r), 1)),
                name,
                kind,
            }
        })
        .collect();
    // Primary key first, then unique, then foreign keys — the order a reader looks for them.
    let rank = |k: &str| match k {
        "PRIMARY KEY" => 0,
        "UNIQUE" => 1,
        "FOREIGN KEY" => 2,
        _ => 3,
    };
    out.sort_by(|a, b| rank(&a.kind).cmp(&rank(&b.kind)).then(a.name.cmp(&b.name)));
    Ok(out)
}

/// A column's declared type with its length or precision put back.
fn type_spec(data_type: &str, length: &str, precision: &str, scale: &str) -> String {
    match data_type {
        "character varying" | "character" if !length.is_empty() => {
            let short = if data_type == "character" {
                "char"
            } else {
                "varchar"
            };
            format!("{short}({length})")
        },
        // The catalog gives a vector's dimension as its length.
        "vector" if !length.is_empty() => format!("vector({length})"),
        "numeric" if !precision.is_empty() => {
            if scale.is_empty() || scale == "0" {
                format!("numeric({precision})")
            } else {
                format!("numeric({precision},{scale})")
            }
        },
        other => other.to_owned(),
    }
}

/// A catalog flag that is set. Releases before 0.1.0-beta.22 give the `nusadb_*` flags as the
/// text `t` / `f`; from then on they are BOOLEAN and read `true` / `false`.
fn is_true(flag: &str) -> bool {
    matches!(flag, "t" | "true" | "TRUE" | "YES")
}

/// A catalog flag that is cleared, in either form `is_true` reads.
fn is_false(flag: &str) -> bool {
    matches!(flag, "f" | "false" | "FALSE" | "NO")
}

/// Render one value for the grid; `None` is SQL `NULL`.
fn render(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Text(text) | Value::Numeric(text) | Value::Typed { text, .. } => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// The SQL name of a column type, as the grid header shows it.
fn type_name(tag: TypeTag) -> String {
    match tag {
        TypeTag::Unknown => "?".to_owned(),
        TypeTag::Int => "int".to_owned(),
        TypeTag::TimestampTz => "timestamptz".to_owned(),
        TypeTag::TimeTz => "timetz".to_owned(),
        TypeTag::ArrayOf(_) | TypeTag::Array => "array".to_owned(),
        other => format!("{other:?}").to_lowercase(),
    }
}

/// A statement error in the user's terms: the server's own message, which already names the
/// object it is about, without the driver's "server error [..]" framing.
fn describe_statement_error(error: &Error) -> String {
    match error {
        Error::Server { message, .. } => message.clone(),
        other => describe(other),
    }
}

impl ConnectionProbe for DriverProbe {
    fn probe(&self, params: &ConnectionParams, report: ProbeReport) {
        let config = match build_config(params) {
            Ok(config) => config,
            // A bad CA file is a local problem, not a server one; answer immediately rather
            // than opening a socket that was never going to be trusted.
            Err(message) => {
                report(ProbeOutcome::Failed { message });
                return;
            },
        };

        let endpoint = match &params.ssh {
            Some(t) => format!(
                "{} through SSH {}@{}:{}",
                params.endpoint(),
                t.user,
                t.host,
                t.port
            ),
            None => params.endpoint(),
        };
        let init_sql = params.init_sql.clone();
        self.runtime.spawn(async move {
            report(attempt(&config, &endpoint, &init_sql).await);
        });
    }
}

/// Translate connection parameters into the driver's configuration.
fn build_config(params: &ConnectionParams) -> Result<Config, String> {
    // Behind an SSH host, the session goes to the local end of a tunnel.
    let (host, port) = match &params.ssh {
        Some(ssh) => (
            "127.0.0.1".to_owned(),
            crate::tunnel::local_port(ssh, &params.host, params.port)?,
        ),
        None => (params.host.clone(), params.port),
    };
    let mut config = Config {
        host,
        port,
        user: params.user.clone(),
        database: params.database.clone(),
        // An empty password means trust-on-startup, which is a different handshake from an
        // empty SCRAM secret — so it is sent as no password rather than as "". The driver's
        // default carries a password, so this must be set explicitly either way.
        password: (!params.password.is_empty()).then(|| params.password.clone()),
        connect_timeout: Some(crate::prefs::connect_timeout()),
        ..Config::default()
    };

    if params.tls {
        let pem = fs::read(&params.ca_path)
            .map_err(|error| format!("Cannot read the CA bundle at {}: {error}", params.ca_path))?;
        if !String::from_utf8_lossy(&pem).contains("-----BEGIN CERTIFICATE-----") {
            return Err(format!(
                "The file at {} is not a PEM certificate bundle.",
                params.ca_path
            ));
        }
        config.tls = Some(TlsConfig::with_ca_pem(pem));
    }

    Ok(config)
}

/// Connect, prove the session works, and disconnect again.
///
/// A handshake alone is not proof of a usable database — the role may authenticate and still
/// be unable to run anything — so one trivial round trip is made before calling it reachable.
async fn attempt(config: &Config, endpoint: &str, init_sql: &str) -> ProbeOutcome {
    let started = Instant::now();
    let mut conn = match AsyncConnection::connect_config(config).await {
        Ok(conn) => conn,
        Err(error) => {
            return ProbeOutcome::Failed {
                message: describe(&error),
            };
        },
    };
    let connected = started.elapsed();
    if let Err(message) = run_init_sql(&mut conn, init_sql).await {
        conn.close().await;
        return ProbeOutcome::Failed { message };
    }

    let outcome = match conn.query("SELECT version()").await {
        Ok(result) => {
            let version = result
                .rows
                .first()
                .and_then(|r| r.values().first().and_then(render))
                .unwrap_or_default();
            ProbeOutcome::Reachable {
                detail: format!(
                    "Connected to {endpoint} in {} as {}. {}",
                    crate::backend::format_elapsed(connected),
                    config.user,
                    if version.is_empty() {
                        "The server answers queries.".to_owned()
                    } else {
                        format!("Server: {version}.")
                    }
                ),
            }
        },
        Err(error) => ProbeOutcome::Failed {
            message: describe(&error),
        },
    };

    // The test holds no session, so the socket is closed either way.
    conn.close().await;
    outcome
}

/// Put a driver error in the user's terms.
fn describe(error: &Error) -> String {
    match error {
        Error::Io(inner) if inner.kind() == std::io::ErrorKind::TimedOut => format!(
            "No answer within {}s. Check the host, the port, and any firewall in between.",
            crate::prefs::connect_timeout().as_secs()
        ),
        Error::Io(inner) if inner.kind() == std::io::ErrorKind::ConnectionRefused => {
            "Connection refused. Nothing is listening on that port.".to_owned()
        },
        Error::Io(inner) => format!("Could not reach the server: {inner}"),
        Error::Auth(inner) => format!("Authentication failed: {inner}"),
        Error::Server { code, message } => {
            format!("Server rejected the connection [{code}]: {message}")
        },
        Error::Protocol(inner) => format!("The server spoke an unexpected protocol: {inner}"),
        Error::Config(inner) => format!("The connection settings are not usable: {inner}"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_flags_read_in_both_forms() {
        assert!(super::is_true("t") && super::is_true("true"));
        assert!(!super::is_true("f") && !super::is_true("false") && !super::is_true(""));
        assert!(super::is_false("f") && super::is_false("false"));
        assert!(!super::is_false("t") && !super::is_false(""));
    }

    #[test]
    fn an_index_statement_gives_its_keys() {
        assert_eq!(
            super::index_keys(
                "CREATE INDEX o_lower ON public.o USING btree (lower(customer)) WHERE (t > 1)"
            )
            .as_deref(),
            Some("lower(customer)")
        );
        assert_eq!(super::index_keys("CREATE INDEX x ON t (a)"), None);
    }

    #[test]
    fn catalog_lists_read_by_their_lengths() {
        assert_eq!(super::framed("3:INT4:TEXT"), ["INT", "TEXT"]);
        assert_eq!(
            super::framed("9:VECTOR(3)13:NUMERIC(10,2)"),
            ["VECTOR(3)", "NUMERIC(10,2)"]
        );
        assert!(super::framed("").is_empty());
        assert_eq!(
            super::procedure_params("i1:a3:INTo5:total7:NUMERIC"),
            "a int, OUT total numeric"
        );
    }

    use super::*;

    /// Parameters pointing at a port nothing is listening on.
    fn unreachable() -> ConnectionParams {
        ConnectionParams {
            // Port 1 on the loopback interface: reserved, and never a NusaDB listener.
            port: 1,
            ..ConnectionParams::default()
        }
    }

    #[test]
    fn tls_with_a_missing_ca_file_fails_before_any_socket_is_opened() {
        let params = ConnectionParams {
            tls: true,
            ca_path: "no/such/ca.pem".to_owned(),
            ..ConnectionParams::default()
        };

        match build_config(&params) {
            Err(message) => {
                assert!(
                    message.contains("no/such/ca.pem"),
                    "names the file: {message}"
                );
            },
            other => panic!("expected a failure naming the CA file, got {other:?}"),
        }
    }

    #[test]
    fn a_plaintext_configuration_is_accepted() {
        assert!(build_config(&ConnectionParams::default()).is_ok());
    }

    #[test]
    fn an_unreachable_server_is_reported_as_failed_not_as_unavailable() {
        let probe = DriverProbe::new().expect("runtime starts");
        let (tx, rx) = std::sync::mpsc::channel();
        probe.probe(
            &unreachable(),
            Box::new(move |outcome| {
                let _ = tx.send(outcome);
            }),
        );

        let outcome = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the probe reports within the timeout");
        match outcome {
            ProbeOutcome::Failed { message } => {
                assert!(!message.is_empty(), "the failure explains itself");
            },
            other => panic!("expected Failed for a dead port, got {other:?}"),
        }
    }
}
