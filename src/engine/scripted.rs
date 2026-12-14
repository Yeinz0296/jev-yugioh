//! Offline scripted [`DuelEngine`] for tests.

use super::{Board, DuelEngine, EngineError, RawMessage};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One scripted response to a [`DuelEngine::process`] call.
pub struct ScriptedStep {
    pub messages: Result<Vec<RawMessage>, EngineError>,
    pub ended: bool,
    pub delay: Duration,
}

impl ScriptedStep {
    pub fn ok(msgs: Vec<RawMessage>) -> Self {
        ScriptedStep {
            messages: Ok(msgs),
            ended: false,
            delay: Duration::ZERO,
        }
    }

    pub fn ended(msgs: Vec<RawMessage>) -> Self {
        ScriptedStep {
            messages: Ok(msgs),
            ended: true,
            delay: Duration::ZERO,
        }
    }

    pub fn err(err: impl Into<EngineError>) -> Self {
        ScriptedStep {
            messages: Err(err.into()),
            ended: false,
            delay: Duration::ZERO,
        }
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

/// Offline [`DuelEngine`] that replays pre-recorded message batches and records sent responses.
pub struct ScriptedEngine {
    steps: VecDeque<ScriptedStep>,
    ended: bool,
    responses: Arc<Mutex<Vec<Vec<u8>>>>,
    board: Board,
}

impl ScriptedEngine {
    pub fn new(steps: Vec<ScriptedStep>) -> Self {
        ScriptedEngine {
            steps: steps.into(),
            ended: false,
            responses: Arc::new(Mutex::new(Vec::new())),
            board: Board::default(),
        }
    }

    pub fn from_batches(batches: Vec<Vec<RawMessage>>) -> Self {
        Self::new(batches.into_iter().map(ScriptedStep::ok).collect())
    }

    pub fn with_board(mut self, board: Board) -> Self {
        self.board = board;
        self
    }

    /// Shared handle to every byte slice passed to [`DuelEngine::respond`].
    pub fn responses(&self) -> Arc<Mutex<Vec<Vec<u8>>>> {
        Arc::clone(&self.responses)
    }
}

impl DuelEngine for ScriptedEngine {
    fn process(&mut self) -> Result<Vec<RawMessage>, EngineError> {
        let Some(step) = self.steps.pop_front() else {
            self.ended = true;
            return Ok(Vec::new());
        };
        if !step.delay.is_zero() {
            std::thread::sleep(step.delay);
        }
        self.ended = step.ended;
        step.messages
    }

    fn respond(&mut self, bytes: &[u8]) {
        self.responses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(bytes.to_vec());
    }

    fn is_ended(&self) -> bool {
        self.ended
    }

    fn board(&mut self) -> Result<Board, EngineError> {
        Ok(self.board.clone())
    }
}
