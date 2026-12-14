//! Running one Duel between two Pilots and logging every decision as JSONL.

pub mod record;
pub mod session;

pub use record::{DecisionLog, DuelRecord, DuelStart, RunMeta};
pub use session::{DuelSession, Pending, SessionError, Step};

use crate::data::cards::{CardDb, CardId};
use crate::engine::{DuelEngine, DuelSetup, EngineDuel, EngineError};
use crate::pilot::Pilot;
use anyhow::Result;
use serde::Serialize;
use std::io::Write;

const DECISION_CAP: u32 = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum DuelOutcome {
    Win { winner: u8, reason: u32 },
    Draw,
    Aborted { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DuelResult {
    pub outcome: DuelOutcome,
    pub turns: u32,
    /// Number of logged decisions, including re-asks after `MSG_RETRY`.
    pub decisions: u32,
}

/// Runs a Duel over any [`DuelEngine`] and closes `record` with a single
/// `"duel_end"` line on every outcome (including startup, timeout, engine,
/// parse, Pilot, or encoding errors). Only writer I/O errors return `Err`.
pub fn play_duel_with_engine<E: DuelEngine, W: Write>(
    engine: Result<E, EngineError>,
    db: &CardDb,
    known: Vec<CardId>,
    pilots: [&mut dyn Pilot; 2],
    mut record: DuelRecord<W>,
) -> Result<(DuelResult, W)> {
    let engine = match engine {
        Ok(e) => e,
        Err(EngineError::Timeout) => {
            return Ok(record.finish(
                DuelOutcome::Aborted {
                    reason: "engine timeout".into(),
                },
                0,
            )?);
        }
        Err(EngineError::Other(e)) => {
            return Ok(record.finish(
                DuelOutcome::Aborted {
                    reason: format!("starting the Duel: {e:#}"),
                },
                0,
            )?);
        }
    };

    let mut session = DuelSession::new(engine, db, known);
    let mut pilots = pilots;

    let outcome = loop {
        match session.next() {
            Ok(Step::Ended(outcome)) => {
                record.note_turn(session.turn());
                break outcome;
            }
            Ok(Step::Pending(mut pending)) => {
                record.note_turn(pending.turn());
                if record.decisions() >= DECISION_CAP {
                    break DuelOutcome::Aborted {
                        reason: "decision cap".into(),
                    };
                }
                let me = pending.decision().player;
                let pilot = &mut pilots[usize::from(me)];
                let (picks, confidence, note, forced) =
                    if let Some(picks) = pending.decision().forced() {
                        (picks, None, None, true)
                    } else {
                        let board = match pending.board() {
                            Ok(b) => b,
                            Err(EngineError::Timeout) => {
                                break DuelOutcome::Aborted {
                                    reason: "engine timeout".into(),
                                };
                            }
                            Err(EngineError::Other(e)) => {
                                break DuelOutcome::Aborted {
                                    reason: format!("board error: {e:#}"),
                                };
                            }
                        };
                        let view = pending.view(&board);
                        match pilot.decide(&view) {
                            Ok(c) => (c.picks, c.confidence, c.note, false),
                            Err(e) => {
                                break DuelOutcome::Aborted {
                                    reason: format!("pilot {}: {e:#}", pilot.name()),
                                };
                            }
                        }
                    };
                record.log_decision(&DecisionLog {
                    turn: pending.turn(),
                    player: me,
                    pilot: pilot.name(),
                    decision: pending.decision(),
                    picks: &picks,
                    confidence,
                    forced,
                    prompt: pending.prompt(),
                    note: note.as_ref(),
                })?;
                if let Err(e) = pending.answer(&picks) {
                    break DuelOutcome::Aborted {
                        reason: format!("invalid choice by {}: {e}", pilot.name()),
                    };
                }
            }
            Err(SessionError::Engine(EngineError::Timeout)) => {
                break DuelOutcome::Aborted {
                    reason: "engine timeout".into(),
                };
            }
            Err(SessionError::Engine(EngineError::Other(e))) => {
                break DuelOutcome::Aborted {
                    reason: format!("engine error: {e:#}"),
                };
            }
            Err(SessionError::Parse(e)) => {
                break DuelOutcome::Aborted {
                    reason: format!("parse error: {e:#}"),
                };
            }
            Err(SessionError::UnansweredDecision) => {
                break DuelOutcome::Aborted {
                    reason: "internal error: unanswered decision".into(),
                };
            }
        }
    };

    Ok(record.finish(outcome, session.turn())?)
}

/// Plays one Duel to its end (or an abort) and writes the JSONL log: a
/// `duel_start` line, one line per decision, a `duel_end` line. The log has
/// no timestamps, so the same seed and Pilots give the same bytes.
pub fn play_duel(
    setup: DuelSetup,
    pilots: [&mut dyn Pilot; 2],
    log: &mut dyn Write,
) -> Result<DuelResult> {
    let db = setup.db;
    let known: Vec<CardId> = setup
        .decks
        .iter()
        .flat_map(|d| d.main.iter().chain(&d.extra).copied())
        .collect();
    let start = DuelStart {
        seed: setup.seed,
        deck_sizes: setup.decks.map(|d| (d.main.len(), d.extra.len())),
        pilots: [pilots[0].name().to_string(), pilots[1].name().to_string()],
    };
    let record = DuelRecord::start(log, None, &start)?;
    let engine = EngineDuel::new(setup).map_err(EngineError::Other);
    let (result, _) = play_duel_with_engine(engine, db, known, pilots, record)?;
    Ok(result)
}
