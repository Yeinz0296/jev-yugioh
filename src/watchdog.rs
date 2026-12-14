//! Engine-call heartbeat, watchdog thread, and synchronized Duel log.

use std::fs::File;
use std::io::{self, LineWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(50);

static EPOCH: OnceLock<Instant> = OnceLock::new();

fn now_ms() -> u64 {
    let origin = *EPOCH.get_or_init(Instant::now);
    origin.elapsed().as_millis() as u64
}

/// Tracks whether the thread is currently inside an engine call and for how long.
/// Stores `entered_ms + 1` while busy and `0` while idle.
#[derive(Debug, Default)]
pub struct EngineClock(AtomicU64);

impl EngineClock {
    pub fn enter(&self) {
        self.0.store(now_ms().saturating_add(1), Ordering::Release);
    }

    pub fn leave(&self) {
        self.0.store(0, Ordering::Release);
    }

    pub fn busy_for(&self) -> Option<Duration> {
        let entered = self.0.load(Ordering::Acquire);
        if entered == 0 {
            return None;
        }
        let elapsed = now_ms().saturating_sub(entered - 1);
        Some(Duration::from_millis(elapsed))
    }
}

/// Polls an `EngineClock` and runs `on_timeout` if a single engine call exceeds
/// `limit`, unless disarmed (or dropped) first.
pub struct Watchdog {
    disarm: Sender<()>,
}

impl Watchdog {
    pub fn arm(
        clock: Arc<EngineClock>,
        limit: Duration,
        on_timeout: impl FnOnce() + Send + 'static,
    ) -> Watchdog {
        let (disarm, rx) = mpsc::channel();
        thread::spawn(move || loop {
            match rx.recv_timeout(POLL_INTERVAL) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    if clock.busy_for().is_some_and(|d| d > limit) {
                        on_timeout();
                        return;
                    }
                }
            }
        });
        Watchdog { disarm }
    }

    pub fn disarm(self) {
        let _ = self.disarm.send(());
    }
}

/// A line-buffered JSONL log shared between the Duel loop and the watchdog.
/// Guarantees that at most one `duel_end` line is written and nothing lands after it.
pub struct SharedLog {
    inner: Arc<Mutex<(bool, LineWriter<File>)>>,
    line: Vec<u8>,
}

impl Clone for SharedLog {
    fn clone(&self) -> Self {
        SharedLog {
            inner: Arc::clone(&self.inner),
            line: Vec::new(),
        }
    }
}

impl SharedLog {
    pub fn create(path: &Path) -> io::Result<SharedLog> {
        let file = File::create(path)?;
        Ok(SharedLog {
            inner: Arc::new(Mutex::new((false, LineWriter::new(file)))),
            line: Vec::new(),
        })
    }

    /// Watchdog path: if the log has not ended yet, writes `line` (terminated by
    /// a newline) and marks it ended under the lock. Returns whether it wrote.
    pub fn end_with(&self, line: &str) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (ended, writer) = &mut *guard;
        if *ended {
            return false;
        }
        *ended = true;
        let _ = writer.write_all(line.as_bytes());
        if !line.ends_with('\n') {
            let _ = writer.write_all(b"\n");
        }
        let _ = writer.flush();
        true
    }

    pub fn is_ended(&self) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.0
    }
}

impl Write for SharedLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for &byte in buf {
            self.line.push(byte);
            if byte == b'\n' {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let (ended, writer) = &mut *guard;
                if *ended {
                    self.line.clear();
                    return Err(io::Error::other("the watchdog ended the Duel"));
                }
                let is_end = self.line.starts_with(b"{\"duel_end\"");
                let res = writer.write_all(&self.line);
                self.line.clear();
                res?;
                if is_end {
                    *ended = true;
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.1.flush()
    }
}
