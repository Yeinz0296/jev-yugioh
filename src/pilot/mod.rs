//! Pilots: whoever answers the engine's questions in a Duel.

mod greedy;

pub use greedy::GreedyPilot;

use crate::engine::decision::Decision;
use anyhow::Result;

/// What a Pilot sees when it is asked to decide. Milestone 2 extends this
/// with zones and card text.
#[derive(Debug, Clone, Copy)]
pub struct DecisionView<'a> {
    pub decision: &'a Decision,
    pub turn: u32,
    /// The engine's `PHASE_*` value of the current phase (0 before the first).
    pub phase: u32,
    pub life_points: [i32; 2],
    /// The player the Pilot sits as.
    pub me: u8,
}

/// A Pilot's answer: indices into `decision.options`, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub picks: Vec<usize>,
    pub confidence: Option<f32>,
}

pub trait Pilot {
    fn name(&self) -> &str;
    fn decide(&mut self, view: &DecisionView) -> Result<Choice>;
}

/// Counts consecutive `MSG_RETRY`s so a Pilot that keeps giving an invalid
/// answer cannot stall a Duel.
#[derive(Debug, Default)]
pub struct RetryGuard {
    retries: u32,
}

impl RetryGuard {
    const MAX_CONSECUTIVE: u32 = 3;

    /// Records a retry; the third in a row is an error.
    pub fn on_retry(&mut self) -> Result<(), String> {
        self.retries += 1;
        if self.retries >= Self::MAX_CONSECUTIVE {
            Err("retry loop".to_string())
        } else {
            Ok(())
        }
    }

    /// The engine accepted a response.
    pub fn on_accepted(&mut self) {
        self.retries = 0;
    }
}
