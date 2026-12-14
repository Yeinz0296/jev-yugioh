use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::data::deck::{Deck, ScriptDir};
use jev_yugioh::engine::board::{parse_location, Board, CardState};
use jev_yugioh::engine::{DuelSetup, EngineDuel};
use ocg_sys as sys;
use std::path::PathBuf;

fn push_field(buf: &mut Vec<u8>, flag: u32, payload: &[u8]) {
    let size = (4 + payload.len()) as u16;
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&flag.to_le_bytes());
    buf.extend_from_slice(payload);
}

fn wrap_location(payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

#[test]
fn parses_empty_and_filled_slots() {
    let mut payload = Vec::new();
    // Slot 0: empty zone.
    payload.extend_from_slice(&0u16.to_le_bytes());
    // Slot 1: Blue-Eyes White Dragon, face-up attack, 3000/2500, 2 overlay materials, public.
    push_field(&mut payload, sys::QUERY_CODE, &89631139u32.to_le_bytes());
    push_field(&mut payload, sys::QUERY_POSITION, &1u32.to_le_bytes());
    push_field(&mut payload, sys::QUERY_ATTACK, &3000i32.to_le_bytes());
    push_field(&mut payload, sys::QUERY_DEFENSE, &2500i32.to_le_bytes());
    let mut overlay = Vec::new();
    overlay.extend_from_slice(&2u32.to_le_bytes());
    overlay.extend_from_slice(&100u32.to_le_bytes());
    overlay.extend_from_slice(&200u32.to_le_bytes());
    push_field(&mut payload, sys::QUERY_OVERLAY_CARD, &overlay);
    push_field(&mut payload, sys::QUERY_IS_PUBLIC, &[1u8]);
    push_field(&mut payload, sys::QUERY_END, &[]);

    let slots = parse_location(&wrap_location(&payload)).unwrap();
    assert_eq!(
        slots,
        vec![
            None,
            Some(CardState {
                id: CardId(89631139),
                position: 1,
                attack: 3000,
                defense: 2500,
                materials: 2,
                public: true,
            })
        ]
    );
}

#[test]
fn skips_unknown_flags() {
    let mut payload = Vec::new();
    push_field(&mut payload, sys::QUERY_CODE, &12345u32.to_le_bytes());
    push_field(&mut payload, sys::QUERY_RACE, &42u64.to_le_bytes());
    push_field(&mut payload, 0x4000_0000, &[0xAA, 0xBB, 0xCC]);
    push_field(&mut payload, sys::QUERY_IS_PUBLIC, &[0u8]);
    push_field(&mut payload, sys::QUERY_END, &[]);

    let slots = parse_location(&wrap_location(&payload)).unwrap();
    assert_eq!(
        slots,
        vec![Some(CardState {
            id: CardId(12345),
            position: 0,
            attack: 0,
            defense: 0,
            materials: 0,
            public: false,
        })]
    );
}

#[test]
fn rejects_truncated_buffer() {
    // Shorter than the 4-byte total header.
    assert!(parse_location(&[]).is_err());
    assert!(parse_location(&[1, 2]).is_err());

    // Header claims more bytes than present.
    assert!(parse_location(&10u32.to_le_bytes()).is_err());

    // Card missing QUERY_END.
    let mut no_end = Vec::new();
    push_field(&mut no_end, sys::QUERY_CODE, &100u32.to_le_bytes());
    assert!(parse_location(&wrap_location(&no_end)).is_err());

    // Field size < 4 inside a card slot.
    let mut bad_size = Vec::new();
    push_field(&mut bad_size, sys::QUERY_CODE, &100u32.to_le_bytes());
    bad_size.extend_from_slice(&2u16.to_le_bytes());
    bad_size.extend_from_slice(&[0, 0]);
    assert!(parse_location(&wrap_location(&bad_size)).is_err());

    // Truncated mid-field.
    let mut valid = Vec::new();
    push_field(&mut valid, sys::QUERY_CODE, &100u32.to_le_bytes());
    push_field(&mut valid, sys::QUERY_END, &[]);
    let full = wrap_location(&valid);
    for cut in 0..full.len() {
        if cut == 4 {
            continue;
        }
        assert!(parse_location(&full[..cut]).is_err(), "cut {cut}");
    }
}

#[test]
#[ignore = "needs data/cards.cdb and vendor/CardScripts; run with cargo test --release -- --ignored"]
fn board_after_first_draw() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let db = CardDb::open(&root.join("data/cards.cdb")).unwrap();
    let scripts = ScriptDir::new(root.join("vendor/CardScripts"));
    let text = std::fs::read_to_string(root.join("tests/fixtures/vanilla.ydk")).unwrap();
    let deck = Deck::from_ydk(&text).unwrap();

    let mut duel = EngineDuel::new(DuelSetup {
        db: &db,
        scripts: &scripts,
        decks: [&deck, &deck],
        seed: 1,
    })
    .unwrap();
    let _msgs = duel.process().unwrap();

    let board = Board::read(&duel).unwrap();
    let p0 = &board.players[0];
    assert!(
        (5..=6).contains(&p0.hand.len()),
        "unexpected hand size {}",
        p0.hand.len()
    );
    assert_eq!(p0.deck.len() + p0.hand.len(), 40);
    assert_eq!(p0.monsters.len(), 7);
    assert_eq!(p0.spells.len(), 8);
    assert!(p0.monsters.iter().all(Option::is_none));
    assert!(p0.hand.iter().all(Option::is_some));
}
