//! Human-readable labels and name tables for cards, effects, zones, positions,
//! races, and attributes.

use super::decision::CardRef;
use crate::data::cards::{CardDb, CardId};
use ocg_sys as sys;

pub const POSITIONS: [(u32, &str); 4] = [
    (sys::POS_FACEUP_ATTACK, "face-up Attack"),
    (sys::POS_FACEDOWN_ATTACK, "face-down Attack"),
    (sys::POS_FACEUP_DEFENSE, "face-up Defense"),
    (sys::POS_FACEDOWN_DEFENSE, "face-down Defense"),
];

pub fn position_name(pos: u32) -> &'static str {
    POSITIONS
        .iter()
        .find(|&&(p, _)| p == pos)
        .map_or("unknown position", |&(_, name)| name)
}

pub fn card_name(db: &CardDb, id: CardId) -> String {
    match db.get(id) {
        Some(c) if !c.name.is_empty() => c.name.clone(),
        _ => format!("#{}", id.0),
    }
}

/// Formats an ocgcore description id:
/// - Card strings (`code << 20 | index`) become `"<card name>: <strings[index]>"`,
///   falling back to `"<card name> effect <index+1>"` when the string is empty.
/// - Small numbers look up `db.system_strings()`, falling back to `"system string N"`.
pub fn desc_label(db: &CardDb, desc: u64) -> String {
    let (code, index) = (desc >> 20, desc & 0xfffff);
    if desc == 0 {
        "no description".to_string()
    } else if code != 0 && code <= u64::from(u32::MAX) {
        let id = CardId(code as u32);
        let name = card_name(db, id);
        let text = db
            .get(id)
            .and_then(|c| c.strings.get(index as usize))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        match text {
            Some(s) => format!("{name}: {s}"),
            None => format!("{name} effect {}", index + 1),
        }
    } else if desc <= u64::from(u32::MAX) {
        match db.system_strings().get(desc as u32) {
            Some(s) => s.to_string(),
            None => format!("system string {desc}"),
        }
    } else {
        format!("system string {desc}")
    }
}

/// Whether `id` is a Pendulum monster in `db`.
pub fn is_pendulum_card(db: &CardDb, id: CardId) -> bool {
    db.get(id).is_some_and(|c| c.kind & sys::TYPE_PENDULUM != 0)
}

/// Human-readable zone name for `(location, 0-based sequence)`.
/// Spell & Trap Zones 1 and 5 are called Pendulum Zones only when `pendulum` is
/// true (a face-up Pendulum monster occupies the zone).
pub fn zone_name(loc: u32, sequence: u32, pendulum: bool) -> String {
    let seq = sequence + 1;
    match loc {
        sys::LOCATION_MZONE if sequence == 5 => "Extra Monster Zone (left)".to_string(),
        sys::LOCATION_MZONE if sequence == 6 => "Extra Monster Zone (right)".to_string(),
        sys::LOCATION_MZONE => format!("Monster Zone {seq}"),
        sys::LOCATION_SZONE if sequence == 0 && pendulum => {
            "Spell & Trap Zone 1 (left Pendulum Zone)".to_string()
        }
        sys::LOCATION_SZONE if sequence == 4 && pendulum => {
            "Spell & Trap Zone 5 (right Pendulum Zone)".to_string()
        }
        sys::LOCATION_SZONE if sequence == 5 => "Field Zone".to_string(),
        sys::LOCATION_SZONE => format!("Spell & Trap Zone {seq}"),
        sys::LOCATION_DECK => format!("Deck {seq}"),
        sys::LOCATION_HAND => format!("hand {seq}"),
        sys::LOCATION_GRAVE => format!("GY {seq}"),
        sys::LOCATION_REMOVED => format!("banished {seq}"),
        sys::LOCATION_EXTRA => format!("Extra Deck {seq}"),
        other => format!("location {other:#x} {seq}"),
    }
}

/// Zone label for a `MSG_SELECT_PLACE` / `MSG_SELECT_DISFIELD` bit index (0..32).
pub fn place_zone_label(bit: u32) -> String {
    let whose = if bit >= 16 { "Opponent's" } else { "Your" };
    let seq = bit % 8;
    let loc = if bit % 16 < 8 {
        sys::LOCATION_MZONE
    } else {
        sys::LOCATION_SZONE
    };
    format!("{whose} {}", zone_name(loc, seq, false))
}

/// Where a card is, 1-based, prefixed `"opponent's "` when the opponent controls it.
pub fn place_label(db: &CardDb, player: u8, c: &CardRef, overlay_index: u32) -> String {
    let whose = if c.controller == player {
        ""
    } else {
        "opponent's "
    };
    let what = if c.location & sys::LOCATION_OVERLAY != 0 {
        let host = zone_name(c.location & !sys::LOCATION_OVERLAY, c.sequence, false);
        format!("material {} of {host}", overlay_index + 1)
    } else {
        zone_name(c.location, c.sequence, is_pendulum_card(db, c.id))
    };
    format!("{whose}{what}")
}

/// `"Alpha (opponent's Monster Zone 2)"`.
pub fn card_label(db: &CardDb, player: u8, c: &CardRef, overlay_index: u32) -> String {
    format!(
        "{} ({})",
        card_name(db, c.id),
        place_label(db, player, c, overlay_index)
    )
}

pub fn effect_label(
    db: &CardDb,
    verb: &str,
    player: u8,
    c: &CardRef,
    overlay_index: u32,
    desc: u64,
) -> String {
    let code = desc >> 20;
    let what = if desc == 0 {
        card_name(db, c.id)
    } else if code == u64::from(c.id.0) {
        desc_label(db, desc)
    } else {
        format!("{} ({})", card_name(db, c.id), desc_label(db, desc))
    };
    format!(
        "{verb} {what} ({})",
        place_label(db, player, c, overlay_index)
    )
}

pub fn sum_value_label(p: u32) -> String {
    let (o1, o2) = (p & 0xffff, p >> 16);
    if o2 != 0 && o2 != o1 {
        format!("{o1} or {o2}")
    } else {
        o1.to_string()
    }
}

pub const RACES: [&str; 32] = [
    "Warrior",
    "Spellcaster",
    "Fairy",
    "Fiend",
    "Zombie",
    "Machine",
    "Aqua",
    "Pyro",
    "Rock",
    "Winged Beast",
    "Plant",
    "Insect",
    "Thunder",
    "Dragon",
    "Beast",
    "Beast-Warrior",
    "Dinosaur",
    "Fish",
    "Sea Serpent",
    "Reptile",
    "Psychic",
    "Divine-Beast",
    "Creator God",
    "Wyrm",
    "Cyberse",
    "Illusion",
    "Cyborg",
    "Magical Knight",
    "High Dragon",
    "Omega Psychic",
    "Celestial Warrior",
    "Galaxy",
];

pub fn race_name(bit: u64) -> String {
    let i = bit.trailing_zeros() as usize;
    match RACES.get(i) {
        Some(name) => name.to_string(),
        None if bit == 0x4000_0000_0000_0000 => "Yokai".to_string(),
        None => format!("race {bit:#x}"),
    }
}

pub fn attribute_name(bit: u32) -> String {
    const NAMES: [&str; 7] = ["EARTH", "WATER", "FIRE", "WIND", "LIGHT", "DARK", "DIVINE"];
    match NAMES.get(bit.trailing_zeros() as usize) {
        Some(name) => name.to_string(),
        None => format!("attribute {bit:#x}"),
    }
}
