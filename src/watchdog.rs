//! A timer thread that runs a closure if it is not disarmed in time.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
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
