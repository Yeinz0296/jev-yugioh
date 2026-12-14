//! A timer thread that runs a closure if it is not disarmed in time.

use std::io::{self, Write};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Runs `on_timeout` on its own thread once `timeout` passes, unless disarmed
/// (or dropped) first.
pub struct Watchdog {
    disarm: Sender<()>,
}

impl Watchdog {
    pub fn arm(timeout: Duration, on_timeout: impl FnOnce() + Send + 'static) -> Watchdog {
        let (disarm, rx) = mpsc::channel();
        thread::spawn(move || {
            if rx.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout) {
                on_timeout();
            }
        });
        Watchdog { disarm }
    }

    pub fn disarm(self) {
        let _ = self.disarm.send(());
    }
}

const FREE: u8 = 0;
const CLAIMED_BY_DUEL: u8 = 1;
const CLAIMED_BY_WATCHDOG: u8 = 2;

/// Decides who writes the single `duel_end` line: the Duel loop or the watchdog.
#[derive(Debug, Default)]
pub struct Claim(AtomicU8);

impl Claim {
    pub fn claim_for_duel(&self) -> bool {
        self.take(CLAIMED_BY_DUEL)
    }

    pub fn claim_for_watchdog(&self) -> bool {
        self.take(CLAIMED_BY_WATCHDOG)
    }

    pub fn watchdog_won(&self) -> bool {
        self.0.load(Ordering::SeqCst) == CLAIMED_BY_WATCHDOG
    }

    fn take(&self, who: u8) -> bool {
        self.0
            .compare_exchange(FREE, who, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

/// A log writer that claims the ending when a `duel_end` line completes.
/// Once the watchdog holds the claim, every line is refused with an error:
/// the watchdog appends its own `duel_end`, and nothing may land after it.
pub struct ClaimingLog<W: Write> {
    inner: W,
    claim: Arc<Claim>,
    line: Vec<u8>,
}

impl<W: Write> ClaimingLog<W> {
    pub fn new(inner: W, claim: Arc<Claim>) -> Self {
        ClaimingLog {
            inner,
            claim,
            line: Vec::new(),
        }
    }
}

impl<W: Write> Write for ClaimingLog<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for &byte in buf {
            self.line.push(byte);
            if byte == b'\n' {
                let refused = if self.line.starts_with(b"{\"duel_end\"") {
                    !self.claim.claim_for_duel()
                } else {
                    self.claim.watchdog_won()
                };
                if refused {
                    self.line.clear();
                    return Err(io::Error::other("the watchdog ended the Duel"));
                }
                self.inner.write_all(&self.line)?;
                self.line.clear();
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
