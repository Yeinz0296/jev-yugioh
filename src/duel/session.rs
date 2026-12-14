//! Duel Session: translates raw engine message batches into pending Decisions
//! and a final [`DuelOutcome`].

use super::DuelOutcome;
use crate::data::cards::{CardDb, CardId};
use crate::engine::decision::Decision;
use crate::engine::labels;
use crate::engine::reader::Reader;
use crate::engine::{Board, DuelEngine, EngineError, RawMessage};
use crate::pilot::DecisionView;
use anyhow::Result;
use ocg_sys as sys;
use std::fmt;

const START_LIFE_POINTS: i32 = 8000;
const DEFAULT_MAX_RETRIES: u32 = 3;
/// `PLAYER_NONE` in `MSG_WIN`: nobody won.
const NO_WINNER: u8 = 2;
/// `HINT_SELECTMSG` from `vendor/ygopro-core/ocgapi_constants.h`.
const HINT_SELECTMSG: u8 = 3;

/// Failure returned by [`DuelSession::next`].
#[derive(Debug)]
pub enum SessionError {
    Engine(EngineError),
    Parse(anyhow::Error),
    UnansweredDecision,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Engine(e) => write!(f, "{e}"),
            SessionError::Parse(e) => write!(f, "parse error: {e:#}"),
            SessionError::UnansweredDecision => write!(f, "previous decision was not answered"),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SessionError::Engine(e) => Some(e),
            SessionError::Parse(e) => Some(e.as_ref()),
            SessionError::UnansweredDecision => None,
        }
    }
}

/// Outcome of one [`DuelSession::next`] step.
pub enum Step<'a, E: DuelEngine> {
    Pending(Pending<'a, E>),
    Ended(DuelOutcome),
}

struct Track {
    turn: u32,
    phase: u32,
    life_points: [i32; 2],
}

impl Track {
    fn new() -> Self {
        Track {
            turn: 0,
            phase: 0,
            life_points: [START_LIFE_POINTS; 2],
        }
    }

    fn update(&mut self, msg: &RawMessage) {
        let mut r = Reader::new(&msg.body);
        let mut read_lp = || -> Option<(usize, i32)> {
            let player = usize::from(r.u8().ok()?);
            let amount = r.u32().ok()?;
            (player < 2).then_some((player, i32::try_from(amount).unwrap_or(i32::MAX)))
        };
        match u32::from(msg.kind) {
            sys::MSG_NEW_TURN => {
                self.turn += 1;
            }
            sys::MSG_NEW_PHASE => {
                if let Ok(p) = r.u16() {
                    self.phase = u32::from(p);
                }
            }
            sys::MSG_DAMAGE | sys::MSG_PAY_LPCOST => {
                if let Some((p, n)) = read_lp() {
                    self.life_points[p] = self.life_points[p].saturating_sub(n);
                }
            }
            sys::MSG_RECOVER => {
                if let Some((p, n)) = read_lp() {
                    self.life_points[p] = self.life_points[p].saturating_add(n);
                }
            }
            sys::MSG_LPUPDATE => {
                if let Some((p, n)) = read_lp() {
                    self.life_points[p] = n;
                }
            }
            _ => {}
        }
    }
}

/// An in-progress Duel translated from raw engine messages into [`Pending`]
/// Decisions and a final [`DuelOutcome`].
pub struct DuelSession<'a, E: DuelEngine> {
    engine: E,
    db: &'a CardDb,
    known: Vec<CardId>,
    track: Track,
    last_decision: Option<Decision>,
    prompts: [Option<String>; 2],
    retries: u32,
    max_retries: u32,
    awaiting_response: bool,
}

impl<'a, E: DuelEngine> DuelSession<'a, E> {
    pub fn new(engine: E, db: &'a CardDb, known: Vec<CardId>) -> Self {
        DuelSession {
            engine,
            db,
            known,
            track: Track::new(),
            last_decision: None,
            prompts: [None, None],
            retries: 0,
            max_retries: DEFAULT_MAX_RETRIES,
            awaiting_response: false,
        }
    }

    pub fn with_max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    pub fn turn(&self) -> u32 {
        self.track.turn
    }

    pub fn into_engine(self) -> E {
        self.engine
    }

    /// Advances the engine until the next Decision or the end of the Duel.
    // Lending step (returns `Step<'_, E>` borrowing `self`), so `Iterator` cannot apply.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Step<'_, E>, SessionError> {
        if self.awaiting_response {
            return Err(SessionError::UnansweredDecision);
        }
        let msgs = self.engine.process().map_err(SessionError::Engine)?;
        let mut retry = false;
        let mut next: Option<Decision> = None;
        for m in &msgs {
            self.track.update(m);
            match u32::from(m.kind) {
                sys::MSG_WIN => {
                    // The engine keeps going after MSG_WIN; the Duel is over.
                    let mut r = Reader::new(&m.body);
                    let winner = r.u8().unwrap_or(NO_WINNER);
                    let reason = u32::from(r.u8().unwrap_or(0));
                    let outcome = if winner == NO_WINNER {
                        DuelOutcome::Draw
                    } else {
                        DuelOutcome::Win { winner, reason }
                    };
                    return Ok(Step::Ended(outcome));
                }
                sys::MSG_RETRY => retry = true,
                sys::MSG_HINT => {
                    // MSG_HINT body: [u8 type][u8 player][u64 data] (operations.cpp).
                    let mut r = Reader::new(&m.body);
                    if let (Ok(kind), Ok(player), Ok(data)) = (r.u8(), r.u8(), r.u64()) {
                        if kind == HINT_SELECTMSG && player < 2 {
                            self.prompts[usize::from(player)] = if data == 0 {
                                None
                            } else if let Ok(code) = u32::try_from(data) {
                                if self.db.get(CardId(code)).is_some() {
                                    Some(format!(
                                        "Select a zone for {}",
                                        labels::card_name(self.db, CardId(code))
                                    ))
                                } else {
                                    Some(labels::desc_label(self.db, data))
                                }
                            } else {
                                Some(labels::desc_label(self.db, data))
                            };
                        }
                    }
                }
                _ => {
                    if let Some(d) =
                        Decision::parse(m, self.db, &self.known).map_err(SessionError::Parse)?
                    {
                        next = Some(d);
                    }
                }
            }
        }

        if retry {
            self.retries += 1;
            if self.retries >= self.max_retries {
                return Ok(Step::Ended(DuelOutcome::Aborted {
                    reason: "retry loop".into(),
                }));
            }
            if self.last_decision.is_none() {
                return Ok(Step::Ended(DuelOutcome::Aborted {
                    reason: "retry without a decision".into(),
                }));
            }
            self.awaiting_response = true;
            let decision = self.last_decision.as_ref().expect("checked above");
            let player = usize::from(decision.player);
            return Ok(Step::Pending(Pending {
                engine: &mut self.engine,
                decision,
                awaiting_response: &mut self.awaiting_response,
                prompt: &mut self.prompts[player],
                turn: self.track.turn,
                phase: self.track.phase,
                life_points: self.track.life_points,
                is_retry: true,
            }));
        }

        self.retries = 0;
        let Some(decision) = next else {
            let reason = if self.engine.is_ended() {
                "engine ended without a winner"
            } else {
                "engine awaits without a decision"
            };
            return Ok(Step::Ended(DuelOutcome::Aborted {
                reason: reason.into(),
            }));
        };
        let player = usize::from(decision.player);
        self.last_decision = Some(decision);
        self.awaiting_response = true;
        let decision = self.last_decision.as_ref().expect("stored above");
        Ok(Step::Pending(Pending {
            engine: &mut self.engine,
            decision,
            awaiting_response: &mut self.awaiting_response,
            prompt: &mut self.prompts[player],
            turn: self.track.turn,
            phase: self.track.phase,
            life_points: self.track.life_points,
            is_retry: false,
        }))
    }
}

/// A single unanswered Decision borrowed from a [`DuelSession`].
pub struct Pending<'a, E: DuelEngine> {
    engine: &'a mut E,
    decision: &'a Decision,
    awaiting_response: &'a mut bool,
    prompt: &'a mut Option<String>,
    turn: u32,
    phase: u32,
    life_points: [i32; 2],
    is_retry: bool,
}

impl<E: DuelEngine> Pending<'_, E> {
    pub fn decision(&self) -> &Decision {
        self.decision
    }

    pub fn turn(&self) -> u32 {
        self.turn
    }

    pub fn phase(&self) -> u32 {
        self.phase
    }

    pub fn life_points(&self) -> [i32; 2] {
        self.life_points
    }

    pub fn is_retry(&self) -> bool {
        self.is_retry
    }

    pub fn prompt(&self) -> Option<&str> {
        self.prompt.as_deref()
    }

    pub fn board(&mut self) -> Result<Board, EngineError> {
        self.engine.board()
    }

    pub fn view<'b>(&'b self, board: &'b Board) -> DecisionView<'b> {
        DecisionView {
            decision: self.decision,
            turn: self.turn,
            phase: self.phase,
            life_points: self.life_points,
            me: self.decision.player,
            board,
            prompt: self.prompt.as_deref(),
        }
    }

    /// Encodes `picks`, sends the response to the engine, clears the player's
    /// selection prompt, and marks the Decision answered.
    pub fn answer(self, picks: &[usize]) -> Result<()> {
        let bytes = self.decision.encode(picks)?;
        self.engine.respond(&bytes);
        *self.awaiting_response = false;
        *self.prompt = None;
        Ok(())
    }
}
