//! In-memory activity log shared between the HTTP handlers and the TUI.
//!
//! When the bridge runs attached to a terminal the entries are rendered by the
//! ratatui dashboard. When it runs headless (no TTY) the log echoes each entry
//! to stdout so nothing is lost.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use chrono::{DateTime, Local};

/// Severity of an activity entry, used by the TUI to pick a colour.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Warn,
    Error,
}

impl Level {
    /// Short fixed-width label shown in the activity log.
    pub fn label(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Success => " OK ",
            Level::Warn => "WARN",
            Level::Error => "FAIL",
        }
    }
}

/// A single timestamped activity entry.
#[derive(Clone)]
pub struct Entry {
    pub time: DateTime<Local>,
    pub level: Level,
    pub message: String,
}

/// Running tally of read attempts, shown in the status panel.
#[derive(Clone, Copy, Default)]
pub struct Counters {
    pub reads_ok: u64,
    pub reads_failed: u64,
    pub emv_ok: u64,
    pub emv_failed: u64,
}

struct Inner {
    entries: VecDeque<Entry>,
    counters: Counters,
}

/// Bounded activity log with read-attempt counters.
pub struct Log {
    inner: Mutex<Inner>,
    capacity: usize,
    echo: AtomicBool,
}

impl Log {
    fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                entries: VecDeque::with_capacity(capacity),
                counters: Counters::default(),
            }),
            capacity,
            echo: AtomicBool::new(false),
        }
    }

    /// When enabled, every pushed entry is also printed to stdout. Used for the
    /// headless (non-TTY) mode where there is no dashboard to render entries.
    pub fn set_echo(&self, echo: bool) {
        self.echo.store(echo, Ordering::Relaxed);
    }

    /// Append an entry, dropping the oldest once the capacity is exceeded.
    pub fn push(&self, level: Level, message: String) {
        if self.echo.load(Ordering::Relaxed) {
            println!("[{}] {}", level.label().trim(), message);
        }
        let entry = Entry {
            time: Local::now(),
            level,
            message,
        };
        let mut inner = self.lock();
        inner.entries.push_back(entry);
        while inner.entries.len() > self.capacity {
            inner.entries.pop_front();
        }
    }

    /// Remove every entry (bound to the `c` key in the TUI).
    pub fn clear(&self) {
        self.lock().entries.clear();
    }

    /// Snapshot the current entries and counters for a single render frame.
    pub fn snapshot(&self) -> (Vec<Entry>, Counters) {
        let inner = self.lock();
        (inner.entries.iter().cloned().collect(), inner.counters)
    }

    /// Record the outcome of a Thai ID read.
    pub fn record_read(&self, ok: bool) {
        let mut inner = self.lock();
        if ok {
            inner.counters.reads_ok += 1;
        } else {
            inner.counters.reads_failed += 1;
        }
    }

    /// Record the outcome of an EMV payment-card read.
    pub fn record_emv(&self, ok: bool) {
        let mut inner = self.lock();
        if ok {
            inner.counters.emv_ok += 1;
        } else {
            inner.counters.emv_failed += 1;
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

static LOG: OnceLock<Arc<Log>> = OnceLock::new();

/// The process-wide activity log, created on first use.
pub fn global() -> &'static Arc<Log> {
    LOG.get_or_init(|| Arc::new(Log::new(500)))
}

pub fn info(message: impl Into<String>) {
    global().push(Level::Info, message.into());
}

pub fn success(message: impl Into<String>) {
    global().push(Level::Success, message.into());
}

pub fn warn(message: impl Into<String>) {
    global().push(Level::Warn, message.into());
}

pub fn error(message: impl Into<String>) {
    global().push(Level::Error, message.into());
}

macro_rules! log_info {
    ($($arg:tt)*) => { $crate::activity::info(format!($($arg)*)) };
}
macro_rules! log_success {
    ($($arg:tt)*) => { $crate::activity::success(format!($($arg)*)) };
}
macro_rules! log_warn {
    ($($arg:tt)*) => { $crate::activity::warn(format!($($arg)*)) };
}
macro_rules! log_error {
    ($($arg:tt)*) => { $crate::activity::error(format!($($arg)*)) };
}

pub(crate) use {log_error, log_info, log_success, log_warn};
