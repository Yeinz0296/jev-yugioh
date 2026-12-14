//! Running one Duel between two Pilots and logging every decision as JSONL.

pub mod session;

pub use session::{DuelSession, Pending, SessionError, Step};

use crate::data::cards::CardId;
use crate::engine::decision::Decision;
use crate::engine::{DuelSetup, EngineDuel, RawMessage};
use crate::pilot::{DecisionView, Pilot};
use anyhow::{Context, Result};
use ocg_sys as sys;
use serde::Serialize;
use serde_json::json;
use std::io::Write;

const START_LIFE_POINTS: i32 = 8000;
const DECISION_CAP: u32 = 5000;
const MAX_CONSECUTIVE_RETRIES: u32 = 3;
/// `PLAYER_NONE` in `MSG_WIN`: nobody won.
const NO_WINNER: u8 = 2;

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
    /// Times a Pilot was asked, including re-asks after `MSG_RETRY`.
    pub decisions: u32,
}

/// What the loop knows about the Duel from the message stream.
struct Track {
    turn: u32,
    phase: u32,
    life_points: [i32; 2],
}

impl Track {
    fn update(&mut self, msg: &RawMessage) {
        let b = &msg.body;
        let lp_change = |b: &[u8]| -> Option<(usize, i32)> {
            let player = usize::from(*b.first()?);
            let amount = u32::from_le_bytes(b.get(1..5)?.try_into().ok()?);
            (player < 2).then_some((player, i32::try_from(amount).unwrap_or(i32::MAX)))
        };
        match u32::from(msg.kind) {
            sys::MSG_NEW_TURN => {
                self.turn += 1;
            }
            sys::MSG_NEW_PHASE => {
                if let Some(p) = b.get(..2) {
                    self.phase = u32::from(u16::from_le_bytes([p[0], p[1]]));
                }
            }
            sys::MSG_DAMAGE | sys::MSG_PAY_LPCOST => {
                if let Some((p, n)) = lp_change(b) {
                    self.life_points[p] = self.life_points[p].saturating_sub(n);
                }
            }
            sys::MSG_RECOVER => {
                if let Some((p, n)) = lp_change(b) {
                    self.life_points[p] = self.life_points[p].saturating_add(n);
                }
            }
            sys::MSG_LPUPDATE => {
                if let Some((p, n)) = lp_change(b) {
                    self.life_points[p] = n;
                }
            }
            _ => {}
        }
    }
}

fn write_line(log: &mut dyn Write, value: &serde_json::Value) -> Result<()> {
    serde_json::to_writer(&mut *log, value)?;
    log.write_all(b"\n")?;
    Ok(())
}

/// Plays one Duel to its end (or an abort) and writes the JSONL log: a
/// `duel_start` line, one line per decision, a `duel_end` line. The log has
/// no timestamps, so the same seed and Pilots give the same bytes.
pub fn play_duel(
    setup: DuelSetup,
    pilots: [&mut dyn Pilot; 2],
    log: &mut dyn Write,
) -> Result<DuelResult> {
    let mut pilots = pilots;
    let db = setup.db;
    let known: Vec<CardId> = setup
        .decks
        .iter()
        .flat_map(|d| d.main.iter().chain(&d.extra).copied())
        .collect();
    write_line(
        log,
        &json!({"duel_start": {
            "seed": setup.seed,
            "decks": setup.decks.map(|d| json!({"main": d.main.len(), "extra": d.extra.len()})),
            "pilots": [pilots[0].name(), pilots[1].name()],
        }}),
    )?;
    let mut duel = EngineDuel::new(setup).context("starting the Duel")?;

    let mut track = Track {
        turn: 0,
        phase: 0,
        life_points: [START_LIFE_POINTS; 2],
    };
    let mut retries = 0u32;
    let mut decisions = 0u32;
    let mut asked: Option<Decision> = None;

    let outcome = 'duel: loop {
        let msgs = duel.process().context("running the engine")?;
        let mut retry = false;
        let mut next: Option<Decision> = None;
        for m in &msgs {
            track.update(m);
            match u32::from(m.kind) {
                sys::MSG_WIN => {
                    // The engine keeps going after MSG_WIN; the Duel is over.
                    let winner = m.body.first().copied().unwrap_or(NO_WINNER);
                    let reason = u32::from(m.body.get(1).copied().unwrap_or(0));
                    break 'duel if winner == NO_WINNER {
                        DuelOutcome::Draw
                    } else {
                        DuelOutcome::Win { winner, reason }
                    };
                }
                sys::MSG_RETRY => retry = true,
                _ => {
                    if let Some(d) = Decision::parse(m, db, &known)? {
                        next = Some(d);
                    }
                }
            }
        }
        let decision = if retry {
            retries += 1;
            if retries >= MAX_CONSECUTIVE_RETRIES {
                break DuelOutcome::Aborted {
                    reason: "retry loop".into(),
                };
            }
            match asked.take() {
                Some(d) => d,
                None => {
                    break DuelOutcome::Aborted {
                        reason: "retry without a decision".into(),
                    }
                }
            }
        } else {
            retries = 0;
            match next {
                Some(d) => d,
                None if duel.is_ended() => {
                    break DuelOutcome::Aborted {
                        reason: "engine ended without a winner".into(),
                    }
                }
                None => {
                    break DuelOutcome::Aborted {
                        reason: "engine awaits without a decision".into(),
                    }
                }
            }
        };
        if decisions >= DECISION_CAP {
            break DuelOutcome::Aborted {
                reason: "decision cap".into(),
            };
        }
        decisions += 1;

        let me = decision.player;
        let pilot = &mut pilots[usize::from(me)];
        let choice = pilot.decide(&DecisionView {
            decision: &decision,
            turn: track.turn,
            phase: track.phase,
            life_points: track.life_points,
            me,
        })?;
        write_line(
            log,
            &json!({
                "turn": track.turn,
                "player": me,
                "pilot": pilot.name(),
                "kind": format!("{:?}", decision.kind),
                "options": decision.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(),
                "picks": choice.picks,
                "confidence": choice.confidence,
            }),
        )?;
        match decision.encode(&choice.picks) {
            Ok(response) => duel.respond(&response),
            Err(e) => {
                break DuelOutcome::Aborted {
                    reason: format!("invalid choice by {}: {e}", pilot.name()),
                }
            }
        }
        asked = Some(decision);
    };

    let result = DuelResult {
        outcome,
        turns: track.turn,
        decisions,
    };
    write_line(log, &json!({"duel_end": result}))?;
    Ok(result)
}
