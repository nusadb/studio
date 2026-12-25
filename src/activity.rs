//! What each of Studio's own sessions is doing, for the Monitor's Sessions panel.
//!
//! A server from 0.1.0-beta.25 on lists every session itself (`nusadb_sessions`); an older one
//! does not, and there the Monitor shows the sessions this Studio holds: one per database, with
//! the statement it is running.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

/// One session's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// The statement running now; `None` when idle.
    pub sql: Option<String>,
    /// When that statement started, or when the session went idle.
    pub since: Instant,
    /// A transaction is open (or failed) on the session.
    pub in_txn: bool,
}

type Key = (u32, String);

static SESSIONS: Mutex<Option<HashMap<Key, Activity>>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut HashMap<Key, Activity>) -> R) -> R {
    let mut guard = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(HashMap::new))
}

/// `sql` started on the session of `server`/`database`.
pub fn running(server: u32, database: &str, sql: &str) {
    with(|m| {
        let in_txn = m
            .get(&(server, database.to_owned()))
            .is_some_and(|a| a.in_txn);
        m.insert(
            (server, database.to_owned()),
            Activity {
                sql: Some(sql.to_owned()),
                since: Instant::now(),
                in_txn,
            },
        );
    });
}

/// The session finished its statements; `in_txn` when a transaction is still open.
pub fn idle(server: u32, database: &str, in_txn: bool) {
    with(|m| {
        m.insert(
            (server, database.to_owned()),
            Activity {
                sql: None,
                since: Instant::now(),
                in_txn,
            },
        );
    });
}

/// Every session of `server` was closed.
pub fn forget(server: u32) {
    with(|m| m.retain(|k, _| k.0 != server));
}

/// The sessions held for `server`, by database name.
#[must_use]
pub fn of(server: u32) -> Vec<(String, Activity)> {
    let mut out: Vec<(String, Activity)> = with(|m| {
        m.iter()
            .filter(|(k, _)| k.0 == server)
            .map(|(k, a)| (k.1.clone(), a.clone()))
            .collect()
    });
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_runs_then_idles_and_keeps_its_transaction() {
        // A server number no other test uses: the registry is shared.
        let server = 90_001;
        running(server, "db", "BEGIN");
        idle(server, "db", true);
        running(server, "db", "UPDATE t SET a = 1");
        let now = of(server);
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].1.sql.as_deref(), Some("UPDATE t SET a = 1"));
        assert!(now[0].1.in_txn, "the open transaction carries over");
        idle(server, "db", false);
        assert!(of(server)[0].1.sql.is_none());
        forget(server);
        assert!(of(server).is_empty());
    }
}
