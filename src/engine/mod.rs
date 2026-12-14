//! Running Duels inside ocgcore. All FFI lives in `ffi_duel`; this module is safe code.

pub mod board;
pub mod decision;
mod ffi_duel;
pub mod labels;
pub(crate) mod reader;
pub mod scripted;
pub mod threaded;

use crate::data::cards::CardDb;
use crate::data::deck::{Deck, ScriptDir};
use anyhow::{bail, Result};
use std::fmt;

pub use board::{Board, CardState, Side};
pub use ffi_duel::EngineDuel;
pub use scripted::{ScriptedEngine, ScriptedStep};
pub use threaded::ThreadedEngine;

/// Failure returned by a [`DuelEngine`].
#[derive(Debug)]
pub enum EngineError {
    Timeout,
    Other(anyhow::Error),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Timeout => write!(f, "engine timeout"),
            EngineError::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for EngineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EngineError::Timeout => None,
            EngineError::Other(e) => Some(e.as_ref()),
        }
    }
}

impl From<anyhow::Error> for EngineError {
    fn from(err: anyhow::Error) -> Self {
        EngineError::Other(err)
    }
}

/// Seam between the Duel session and an ocgcore (or scripted/threaded) engine.
pub trait DuelEngine {
    fn process(&mut self) -> Result<Vec<RawMessage>, EngineError>;
    fn respond(&mut self, bytes: &[u8]);
    fn is_ended(&self) -> bool;
    fn board(&mut self) -> Result<Board, EngineError>;
}

/// Everything needed to start one Duel.
pub struct DuelSetup<'a> {
    pub db: &'a CardDb,
    pub scripts: &'a ScriptDir,
    /// Index 0 goes first.
    pub decks: [&'a Deck; 2],
    pub seed: u64,
}

/// One engine message: `kind` is the `MSG_*` id, `body` the bytes after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMessage {
    pub kind: u8,
    pub body: Vec<u8>,
}

/// Splits an ocgcore message buffer: a sequence of `[u32 LE length][length bytes]`
/// records whose first byte is the `MSG_*` id.
pub fn split_messages(buf: &[u8]) -> Result<Vec<RawMessage>> {
    let mut out = Vec::new();
    let mut rest = buf;
    while !rest.is_empty() {
        let Some((len, tail)) = rest.split_first_chunk::<4>() else {
            bail!(
                "truncated message length at byte {}",
                buf.len() - rest.len()
            );
        };
        let len = u32::from_le_bytes(*len) as usize;
        if len == 0 {
            bail!("empty message at byte {}", buf.len() - rest.len());
        }
        if tail.len() < len {
            bail!("message of {len} bytes truncated to {}", tail.len());
        }
        let (record, tail) = tail.split_at(len);
        out.push(RawMessage {
            kind: record[0],
            body: record[1..].to_vec(),
        });
        rest = tail;
    }
    Ok(out)
}
