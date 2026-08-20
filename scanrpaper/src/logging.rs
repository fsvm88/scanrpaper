// SPDX-License-Identifier: GPL-3.0-only

//! Process-wide `tracing` setup for the in-app "Debug log" (`ContextPage::
//! DebugLog`): every `tracing::{info,warn,error,debug}!` call across the
//! app is formatted once and fanned out to two sinks — a log file under
//! the user's data directory (truncated fresh on each launch, since it's
//! meant as "everything this run has done", not an ever-growing history)
//! and an in-memory ring buffer the UI reads from directly, no file I/O
//! needed to populate the dialog.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// How many formatted log lines the in-memory buffer keeps — old lines
/// drop off the front once exceeded, same bound a file would need anyway
/// to stay reasonable to read in a UI dialog.
const MAX_LINES: usize = 5000;

/// A cheap-to-clone handle to the shared in-memory log buffer, held by
/// `AppModel` and read by the Debug log context page. Writing happens
/// exclusively through `tracing` macros via the subscriber `init()`
/// installs — this type itself only exposes read access.
#[derive(Clone)]
pub struct DebugLog {
    lines: Arc<Mutex<VecDeque<String>>>,
}

impl DebugLog {
    /// Every buffered line, oldest first, joined for display.
    pub fn snapshot(&self) -> String {
        self.lines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Writes every formatted log line to both the on-disk file and the
/// shared in-memory ring buffer. `tracing_subscriber::fmt`'s writer is
/// called with arbitrary byte chunks (not necessarily line-aligned), so
/// this buffers a partial line across `write` calls and only pushes to
/// `lines` on each `\n`.
#[derive(Clone)]
struct SharedWriter {
    file: Option<Arc<Mutex<File>>>,
    lines: Arc<Mutex<VecDeque<String>>>,
    partial_line: Arc<Mutex<String>>,
}

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(file) = &self.file
            && let Ok(mut file) = file.lock()
        {
            let _ = file.write_all(buf);
        }

        let text = String::from_utf8_lossy(buf);
        let mut partial_line = self
            .partial_line
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut lines = self
            .lines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for ch in text.chars() {
            if ch == '\n' {
                lines.push_back(std::mem::take(&mut *partial_line));
                if lines.len() > MAX_LINES {
                    lines.pop_front();
                }
            } else {
                partial_line.push(ch);
            }
        }

        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &self.file
            && let Ok(mut file) = file.lock()
        {
            return file.flush();
        }
        Ok(())
    }
}

fn log_file_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("scanrpaper")
        .join("debug.log")
}

/// Installs the process-wide `tracing` subscriber and returns the handle
/// the UI reads from. Must be called exactly once, before any
/// `tracing::*!` call — `main.rs` does this ahead of `cosmic::app::run`
/// and passes the handle through as `AppModel::Flags`.
///
/// The log file open is best-effort: a failure (e.g. no writable data
/// directory) silently degrades to in-memory-only logging rather than
/// blocking startup — the same trade-off this codebase's other
/// best-effort disk writes (`persist_config`, session pruning) already
/// make.
pub fn init() -> DebugLog {
    let lines = Arc::new(Mutex::new(VecDeque::new()));

    let path = log_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .ok()
        .map(Mutex::new)
        .map(Arc::new);

    let writer = SharedWriter {
        file,
        lines: Arc::clone(&lines),
        partial_line: Arc::new(Mutex::new(String::new())),
    };

    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_target(true)
        .finish();
    // Best-effort: a second `init()` call (shouldn't happen — see this
    // function's doc comment) would otherwise panic the whole app over a
    // logging setup detail.
    let _ = tracing::subscriber::set_global_default(subscriber);

    DebugLog { lines }
}
