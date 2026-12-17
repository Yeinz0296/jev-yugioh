//! Pilots: whoever answers the engine's questions in a Duel.

mod greedy;
mod jev;
mod profile;
mod teacher;

pub use greedy::GreedyPilot;
pub use jev::JevPilot;
pub use profile::PilotProfile;
pub use teacher::{teacher_log_path, TeacherExchange, TeacherLog, TeacherSink};

use crate::engine::board::Board;
use crate::engine::decision::Decision;
use anyhow::Result;

/// What a Pilot sees when it is asked to decide.
#[derive(Debug, Clone, Copy)]
pub struct DecisionView<'a> {
    pub decision: &'a Decision,
    pub turn: u32,
    /// The engine's `PHASE_*` value of the current phase (0 before the first).
    pub phase: u32,
    pub life_points: [i32; 2],
    /// The player the Pilot sits as.
    pub me: u8,
    pub board: &'a Board,
    pub prompt: Option<&'a str>,
}

/// A Pilot's answer: indices into `decision.options`, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub picks: Vec<usize>,
    pub confidence: Option<f32>,
    pub note: Option<serde_json::Value>,
}

pub trait Pilot {
    fn name(&self) -> &str;
    fn decide(&mut self, view: &DecisionView) -> Result<Choice>;
}
