use super::types::{DrainStats, READ_CHUNK_BYTES};
use crate::protocol::framer::{FramedLine, LineFramer, Stream};
use crate::runtime::log_writer::LogWriter;
use std::fs::File;
use std::io::{self, Read};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

/// Observer receiving every framed line (after it was written to the disk log).
pub type LineObserver = Arc<dyn Fn(FramedLine) + Send + Sync>;

/// Coordinates bounded waiting for the two drain threads without busy polling.
pub(super) struct ReaderTracker {
    finished: Mutex<usize>,
    done: Condvar,
    total: usize,
}

impl ReaderTracker {
    pub(super) fn new(total: usize) -> Arc<Self> {
        Arc::new(Self {
            finished: Mutex::new(0),
            done: Condvar::new(),
            total,
        })
    }

    fn mark_finished(&self) {
        let mut finished = self
            .finished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *finished += 1;
        self.done.notify_all();
    }

    /// Block until every reader reached EOF or `deadline` elapses. Returns
    /// `true` when all readers finished.
    pub(super) fn wait_until(&self, deadline: Instant) -> bool {
        let mut finished = self
            .finished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if *finished >= self.total {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, timeout) = self
                .done
                .wait_timeout(finished, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            finished = guard;
            if timeout.timed_out() && *finished < self.total {
                return false;
            }
        }
    }
}

/// Marks the reader as finished even if its thread unwinds.
struct ReaderDoneGuard(Arc<ReaderTracker>);

impl Drop for ReaderDoneGuard {
    fn drop(&mut self) {
        self.0.mark_finished();
    }
}

pub(super) fn spawn_reader(
    stream: Stream,
    file: File,
    log: Option<Arc<Mutex<LogWriter>>>,
    observer: Option<LineObserver>,
    tracker: Arc<ReaderTracker>,
) -> io::Result<JoinHandle<DrainStats>> {
    std::thread::Builder::new()
        .name(format!("pm-drain-{stream}"))
        .spawn(move || {
            let _done = ReaderDoneGuard(tracker);
            drain_stream(stream, file, log, observer)
        })
}

fn drain_stream(
    stream: Stream,
    file: File,
    log: Option<Arc<Mutex<LogWriter>>>,
    observer: Option<LineObserver>,
) -> DrainStats {
    let mut reader = io::BufReader::with_capacity(READ_CHUNK_BYTES, file);
    let mut framer = LineFramer::new();
    let mut stats = DrainStats::default();
    let mut buffer = vec![0u8; READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                for line in framer.push(stream, &buffer[..read]) {
                    emit_line(line, &log, observer.as_ref(), &mut stats);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if let Some(line) = framer.finish_stream(stream) {
        emit_line(line, &log, observer.as_ref(), &mut stats);
    }
    stats
}

fn emit_line(
    line: FramedLine,
    log: &Option<Arc<Mutex<LogWriter>>>,
    observer: Option<&LineObserver>,
    stats: &mut DrainStats,
) {
    stats.lines += 1;
    if line.truncated {
        stats.truncated_lines += 1;
    }
    if line.invalid_utf8 {
        stats.invalid_utf8_lines += 1;
    }
    if let Some(log) = log {
        let mut guard = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = guard.append_line(line.stream, &line.text);
    }
    if let Some(observer) = observer {
        observer(line);
    }
}

pub(super) fn join_reader(handle: Option<JoinHandle<DrainStats>>, name: &str) -> io::Result<DrainStats> {
    match handle {
        Some(handle) => handle.join().map_err(|_| {
            io::Error::other(format!("{name} reader thread panicked"))
        }),
        None => Ok(DrainStats::default()),
    }
}
