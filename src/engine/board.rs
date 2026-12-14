//! Full board state read from ocgcore's `OCG_DuelQueryLocation` query API.
//! Hidden information is NOT filtered here; callers filter per player.

use super::ffi_duel::EngineDuel;
use super::reader::Reader;
use crate::data::cards::CardId;
use anyhow::{bail, Context, Result};
use ocg_sys as sys;

const BOARD_QUERY_FLAGS: u32 = sys::QUERY_CODE
    | sys::QUERY_POSITION
    | sys::QUERY_ATTACK
    | sys::QUERY_DEFENSE
    | sys::QUERY_OVERLAY_CARD
    | sys::QUERY_IS_PUBLIC;

/// State of a single card in a zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardState {
    pub id: CardId,
    pub position: u32,
    pub attack: i32,
    pub defense: i32,
    pub materials: u32,
    pub public: bool,
}

/// All zones belonging to one player. `monsters` has 7 slots (`LOCATION_MZONE`)
/// and `spells` has 8 slots (`LOCATION_SZONE`), with `None` for empty zones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Side {
    pub hand: Vec<Option<CardState>>,
    pub monsters: Vec<Option<CardState>>,
    pub spells: Vec<Option<CardState>>,
    pub grave: Vec<Option<CardState>>,
    pub banished: Vec<Option<CardState>>,
    pub deck: Vec<Option<CardState>>,
    pub extra: Vec<Option<CardState>>,
}

/// Full truth of both sides of the Duel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Board {
    pub players: [Side; 2],
}

impl Board {
    /// Queries every zone of both players from `duel`.
    pub fn read(duel: &EngineDuel<'_>) -> Result<Board> {
        let mut players = [Side::default(), Side::default()];
        for (idx, side) in players.iter_mut().enumerate() {
            let p = idx as u8;
            side.hand = query_parsed(duel, p, sys::LOCATION_HAND, "hand")?;
            side.monsters = query_parsed(duel, p, sys::LOCATION_MZONE, "monsters")?;
            side.spells = query_parsed(duel, p, sys::LOCATION_SZONE, "spells")?;
            side.grave = query_parsed(duel, p, sys::LOCATION_GRAVE, "grave")?;
            side.banished = query_parsed(duel, p, sys::LOCATION_REMOVED, "banished")?;
            side.deck = query_parsed(duel, p, sys::LOCATION_DECK, "deck")?;
            side.extra = query_parsed(duel, p, sys::LOCATION_EXTRA, "extra")?;
        }
        Ok(Board { players })
    }
}

fn query_parsed(
    duel: &EngineDuel<'_>,
    player: u8,
    location: u32,
    label: &str,
) -> Result<Vec<Option<CardState>>> {
    let buf = duel.query_location(player, location, BOARD_QUERY_FLAGS);
    parse_location(&buf).with_context(|| format!("parsing player {player} {label}"))
}

/// Parses the raw buffer returned by `OCG_DuelQueryLocation`.
///
/// Layout:
/// - `[u32 total]` byte length of the following slots payload.
/// - Repeated slots until `total` bytes are consumed:
///   - `[u16 0]` for an empty zone (`None`), or
///   - A sequence of `[u16 size][u32 flag][size - 4 bytes]` fields ending with
///     `QUERY_END` (`Some(CardState)`). Unknown flags are skipped by `size`.
pub fn parse_location(buf: &[u8]) -> Result<Vec<Option<CardState>>> {
    let mut header = Reader::new(buf);
    let total = header.u32()? as usize;
    let Some(payload) = buf.get(4..4 + total) else {
        bail!(
            "query buffer truncated: header claims {total} bytes, got {}",
            buf.len().saturating_sub(4)
        );
    };
    if buf.len() != 4 + total {
        bail!(
            "query buffer length mismatch: header claims {total} bytes, got {}",
            buf.len() - 4
        );
    }

    let mut pos = 0usize;
    let mut slots = Vec::new();
    while pos < payload.len() {
        let size = read_u16(payload, &mut pos)?;
        if size == 0 {
            slots.push(None);
            continue;
        }
        let mut card = CardState {
            id: CardId(0),
            position: 0,
            attack: 0,
            defense: 0,
            materials: 0,
            public: false,
        };
        let mut field_size = size;
        loop {
            if field_size < 4 {
                bail!("invalid query field size {field_size} (must be at least 4)");
            }
            let end = pos + usize::from(field_size);
            let Some(field) = payload.get(pos..end) else {
                bail!(
                    "query field truncated: need {field_size} bytes at offset {pos} of {}",
                    payload.len()
                );
            };
            pos = end;

            let mut r = Reader::new(field);
            let flag = r.u32()?;
            match flag {
                sys::QUERY_END => {
                    slots.push(Some(card));
                    break;
                }
                sys::QUERY_CODE => card.id = CardId(r.u32()?),
                sys::QUERY_POSITION => card.position = r.u32()?,
                sys::QUERY_ATTACK => card.attack = r.u32()? as i32,
                sys::QUERY_DEFENSE => card.defense = r.u32()? as i32,
                sys::QUERY_OVERLAY_CARD => card.materials = r.u32()?,
                sys::QUERY_IS_PUBLIC => card.public = r.u8()? != 0,
                _ => {}
            }

            if pos >= payload.len() {
                bail!("query card slot truncated before QUERY_END");
            }
            field_size = read_u16(payload, &mut pos)?;
        }
    }
    Ok(slots)
}

fn read_u16(buf: &[u8], pos: &mut usize) -> Result<u16> {
    let Some(bytes) = buf.get(*pos..*pos + 2) else {
        bail!(
            "query buffer truncated reading u16 at offset {} of {}",
            *pos,
            buf.len()
        );
    };
    *pos += 2;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}
