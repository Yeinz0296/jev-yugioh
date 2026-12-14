//! Isolates a [`DuelEngine`] on a worker thread so startup and each `process`
//! call are bounded by `recv_timeout` while idle/Pilot time is ignored.

use super::{Board, DuelEngine, DuelSetup, EngineDuel, EngineError, RawMessage};
use crate::data::cards::CardDb;
use crate::data::deck::{Deck, ScriptDir};
use anyhow::{anyhow, Result};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

enum Cmd {
    Process(mpsc::Sender<Result<(Vec<RawMessage>, bool), EngineError>>),
    Respond(Vec<u8>),
    Board(mpsc::Sender<Result<Board, EngineError>>),
}

/// Runs a [`DuelEngine`] on a dedicated worker thread with per-call `recv_timeout`.
/// Dropping detaches the worker (healthy workers exit on channel close; hung workers
/// are reaped when the process exits).
pub struct ThreadedEngine {
    cmd_tx: mpsc::Sender<Cmd>,
    timeout: Duration,
    ended: bool,
    timed_out: bool,
}

impl ThreadedEngine {
    /// Spawns a worker thread constructing an owned `'static` engine via `make`.
    pub fn spawn<E: DuelEngine>(
        timeout: Duration,
        make: impl FnOnce() -> Result<E> + Send + 'static,
    ) -> Result<Self, EngineError> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (init_tx, init_rx) = mpsc::channel();
        thread::spawn(move || {
            run_worker(make(), init_tx, cmd_rx);
        });
        wait_for_worker(timeout, cmd_tx, init_rx)
    }

    /// Spawns a worker thread owning `db`, `scripts`, and `decks` on its stack so
    /// [`EngineDuel`] can borrow them without `Box::leak` or `unsafe`.
    pub fn spawn_duel(
        timeout: Duration,
        db: Arc<CardDb>,
        scripts: Arc<ScriptDir>,
        decks: [Deck; 2],
        seed: u64,
    ) -> Result<Self, EngineError> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (init_tx, init_rx) = mpsc::channel();
        thread::spawn(move || {
            let setup = DuelSetup {
                db: &db,
                scripts: &scripts,
                decks: [&decks[0], &decks[1]],
                seed,
            };
            run_worker(EngineDuel::new(setup), init_tx, cmd_rx);
        });
        wait_for_worker(timeout, cmd_tx, init_rx)
    }
}

fn wait_for_worker(
    timeout: Duration,
    cmd_tx: mpsc::Sender<Cmd>,
    init_rx: mpsc::Receiver<Result<bool, EngineError>>,
) -> Result<ThreadedEngine, EngineError> {
    match init_rx.recv_timeout(timeout) {
        Ok(Ok(ended)) => Ok(ThreadedEngine {
            cmd_tx,
            timeout,
            ended,
            timed_out: false,
        }),
        Ok(Err(e)) => Err(e),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(EngineError::Timeout),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(EngineError::Other(anyhow!(
            "engine worker exited during startup"
        ))),
    }
}

fn run_worker<E: DuelEngine>(
    engine: Result<E>,
    init_tx: mpsc::Sender<Result<bool, EngineError>>,
    cmd_rx: mpsc::Receiver<Cmd>,
) {
    let mut engine = match engine {
        Ok(e) => {
            if init_tx.send(Ok(e.is_ended())).is_err() {
                return;
            }
            e
        }
        Err(err) => {
            let _ = init_tx.send(Err(EngineError::Other(err)));
            return;
        }
    };
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            Cmd::Process(reply_tx) => {
                let res = engine.process().map(|msgs| (msgs, engine.is_ended()));
                if reply_tx.send(res).is_err() {
                    return;
                }
            }
            Cmd::Respond(bytes) => engine.respond(&bytes),
            Cmd::Board(reply_tx) => {
                if reply_tx.send(engine.board()).is_err() {
                    return;
                }
            }
        }
    }
}

impl DuelEngine for ThreadedEngine {
    fn process(&mut self) -> Result<Vec<RawMessage>, EngineError> {
        if self.timed_out {
            return Err(EngineError::Timeout);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.cmd_tx.send(Cmd::Process(reply_tx)).is_err() {
            return Err(EngineError::Other(anyhow!("engine worker disconnected")));
        }
        match reply_rx.recv_timeout(self.timeout) {
            Ok(Ok((msgs, ended))) => {
                self.ended = ended;
                Ok(msgs)
            }
            Ok(Err(e)) => Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.timed_out = true;
                Err(EngineError::Timeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(EngineError::Other(anyhow!("engine worker exited")))
            }
        }
    }

    fn respond(&mut self, bytes: &[u8]) {
        if !self.timed_out {
            let _ = self.cmd_tx.send(Cmd::Respond(bytes.to_vec()));
        }
    }

    fn is_ended(&self) -> bool {
        self.ended
    }

    fn board(&mut self) -> Result<Board, EngineError> {
        if self.timed_out {
            return Err(EngineError::Timeout);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.cmd_tx.send(Cmd::Board(reply_tx)).is_err() {
            return Err(EngineError::Other(anyhow!("engine worker disconnected")));
        }
        match reply_rx.recv_timeout(self.timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.timed_out = true;
                Err(EngineError::Timeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(EngineError::Other(anyhow!("engine worker exited")))
            }
        }
    }
}
