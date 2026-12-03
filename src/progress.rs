//! How far the running script has got, written by the driver and read by the UI's timer.

use std::sync::atomic::{AtomicUsize, Ordering};

static DONE: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicUsize = AtomicUsize::new(0);

/// A script of `total` statements starts.
pub fn start(total: usize) {
    DONE.store(0, Ordering::Relaxed);
    TOTAL.store(total, Ordering::Relaxed);
}

/// One more statement finished.
pub fn step() {
    DONE.fetch_add(1, Ordering::Relaxed);
}

/// (finished, total) of the script running now.
#[must_use]
pub fn get() -> (usize, usize) {
    (DONE.load(Ordering::Relaxed), TOTAL.load(Ordering::Relaxed))
}
