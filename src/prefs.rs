//! Preferences the running code consults (Settings screen): read where they apply, written
//! when settings load or change. Visual ones (theme, line numbers, NULL text, striped rows)
//! live in the `Prefs` global of the UI instead.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use crate::settings::Settings;

/// Suggest names while typing (Ctrl+Space works either way).
static SUGGEST: AtomicBool = AtomicBool::new(true);
/// Ask before destructive statements on development servers (production always asks).
static CONFIRM_DEV: AtomicBool = AtomicBool::new(true);
/// A failing statement stops the rest of the script.
static STOP_ON_ERROR: AtomicBool = AtomicBool::new(true);
/// Format SQL writes keywords in upper case.
static UPPER_KEYWORDS: AtomicBool = AtomicBool::new(true);
/// CSV field separator.
static CSV_SEPARATOR: AtomicU8 = AtomicU8::new(b',');
/// CSV files start with a header row.
static CSV_HEADER: AtomicBool = AtomicBool::new(true);
/// Count the rows of every table when a Tables folder opens.
static COUNT_ROWS: AtomicBool = AtomicBool::new(false);
/// Manual commit: a script starts a transaction the user ends with Commit or Rollback.
static MANUAL_COMMIT: AtomicBool = AtomicBool::new(false);
/// Statement timeout in seconds (0: none).
static TIMEOUT_SECS: AtomicU32 = AtomicU32::new(0);
/// Seconds to wait for a server to answer a connection.
static CONNECT_SECS: AtomicU32 = AtomicU32::new(8);

pub fn apply(s: &Settings) {
    SUGGEST.store(s.suggest, Ordering::Relaxed);
    CONFIRM_DEV.store(s.confirm_dev, Ordering::Relaxed);
    STOP_ON_ERROR.store(s.stop_on_error, Ordering::Relaxed);
    UPPER_KEYWORDS.store(s.keyword_upper, Ordering::Relaxed);
    CSV_SEPARATOR.store(
        match s.csv_separator.as_str() {
            "semicolon" => b';',
            "tab" => b'\t',
            _ => b',',
        },
        Ordering::Relaxed,
    );
    CSV_HEADER.store(s.csv_header, Ordering::Relaxed);
    COUNT_ROWS.store(s.count_rows, Ordering::Relaxed);
    MANUAL_COMMIT.store(!s.auto_commit, Ordering::Relaxed);
    TIMEOUT_SECS.store(s.statement_timeout, Ordering::Relaxed);
    CONNECT_SECS.store(s.connect_timeout, Ordering::Relaxed);
}

#[must_use]
pub fn count_rows() -> bool {
    COUNT_ROWS.load(Ordering::Relaxed)
}

#[must_use]
pub fn manual_commit() -> bool {
    MANUAL_COMMIT.load(Ordering::Relaxed)
}

/// The statement timeout in milliseconds, 0 for none.
#[must_use]
pub fn statement_timeout_ms() -> u64 {
    u64::from(TIMEOUT_SECS.load(Ordering::Relaxed)) * 1000
}

#[must_use]
pub fn connect_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(u64::from(CONNECT_SECS.load(Ordering::Relaxed).max(1)))
}

#[must_use]
pub fn suggest() -> bool {
    SUGGEST.load(Ordering::Relaxed)
}

#[must_use]
pub fn confirm_dev() -> bool {
    CONFIRM_DEV.load(Ordering::Relaxed)
}

#[must_use]
pub fn stop_on_error() -> bool {
    STOP_ON_ERROR.load(Ordering::Relaxed)
}

#[must_use]
pub fn upper_keywords() -> bool {
    UPPER_KEYWORDS.load(Ordering::Relaxed)
}

#[must_use]
pub fn csv_separator() -> char {
    char::from(CSV_SEPARATOR.load(Ordering::Relaxed))
}

#[must_use]
pub fn csv_header() -> bool {
    CSV_HEADER.load(Ordering::Relaxed)
}
