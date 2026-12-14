//! Decision parsing and response encoding. Hand-built messages follow the
//! byte layouts `vendor/ygopro-core/playerop.cpp` writes; captured fixtures
//! under `tests/fixtures/decisions/` come from real Duels between Meta Decks.

use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::engine::decision::{Action, CardRef, Decision, DecisionKind};
use jev_yugioh::engine::RawMessage;
use ocg_sys as sys;
use rusqlite::Connection;
use std::path::Path;

const HAND: u8 = 0x02;
const MZONE: u8 = 0x04;
const SZONE: u8 = 0x08;
const GRAVE: u8 = 0x10;

/// 100 "Alpha" Normal Monster, 101 "Beta" Effect Monster, 102 "Gamma" Spell,
/// 103 "Delta" alt art of 101.
fn mini_db(dir: &Path) -> CardDb {
    let path = dir.join("mini.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);
         INSERT INTO datas VALUES (100, 3, 0, 0, 17, 1000, 1000, 4, 1, 16, 0);
         INSERT INTO datas VALUES (101, 3, 0, 0, 33, 1800, 1000, 4, 8, 32, 0);
         INSERT INTO datas VALUES (102, 3, 0, 0, 2, 0, 0, 0, 0, 0, 0);
         INSERT INTO datas VALUES (103, 3, 101, 0, 33, 1800, 1000, 4, 8, 32, 0);
         INSERT INTO texts VALUES (100, 'Alpha', '');
         INSERT INTO texts VALUES (101, 'Beta', '');
         INSERT INTO texts VALUES (102, 'Gamma', '');
         INSERT INTO texts VALUES (103, 'Beta', '');",
    )
    .unwrap();
    CardDb::open(&path).unwrap()
}

const KNOWN: [CardId; 4] = [CardId(100), CardId(101), CardId(102), CardId(103)];

/// Little-endian message body builder.
#[derive(Default)]
struct B(Vec<u8>);

impl B {
    fn u8(mut self, v: u8) -> B {
        self.0.push(v);
        self
    }
    fn u16(mut self, v: u16) -> B {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn u32(mut self, v: u32) -> B {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn u64(mut self, v: u64) -> B {
        self.0.extend(v.to_le_bytes());
        self
    }
    /// code, controller u8, location u8, sequence u32
    fn card(self, code: u32, con: u8, loc: u8, seq: u32) -> B {
        self.u32(code).u8(con).u8(loc).u32(seq)
    }
    /// code, controller u8, location u8, sequence u8
    fn card8(self, code: u32, con: u8, loc: u8, seq: u8) -> B {
        self.u32(code).u8(con).u8(loc).u8(seq)
    }
    /// code + loc_info (controller u8, location u8, sequence u32, position u32)
    fn card_info(self, code: u32, con: u8, loc: u8, seq: u32, pos: u32) -> B {
        self.card(code, con, loc, seq).u32(pos)
    }
    fn msg(self, kind: u32) -> RawMessage {
        RawMessage {
            kind: kind as u8,
            body: self.0,
        }
    }
}

fn parse(msg: &RawMessage) -> Decision {
    let dir = tempfile::tempdir().unwrap();
    let db = mini_db(dir.path());
    let d = Decision::parse(msg, &db, &KNOWN)
        .unwrap()
        .expect("a decision");
    assert_distinct_labels(&d);
    d
}

/// Labels are what a player (or Jev) picks from, so no two may be equal.
fn assert_distinct_labels(d: &Decision) {
    let mut seen = std::collections::HashSet::new();
    for o in &d.options {
        assert!(
            seen.insert(&o.label),
            "duplicate label {:?} in {:#?}",
            o.label,
            d.options
        );
    }
}

fn i32le(v: i32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn labels(d: &Decision) -> Vec<&str> {
    d.options.iter().map(|o| o.label.as_str()).collect()
}

fn actions(d: &Decision) -> Vec<Action> {
    d.options.iter().map(|o| o.action.clone()).collect()
}

#[test]
fn non_decision_message_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let db = mini_db(dir.path());
    let draw = B::default().u8(0).u32(1).u32(100).u32(0).msg(sys::MSG_DRAW);
    assert!(Decision::parse(&draw, &db, &KNOWN).unwrap().is_none());
}

#[test]
fn truncated_decision_is_error() {
    let dir = tempfile::tempdir().unwrap();
    let db = mini_db(dir.path());
    let msg = B::default()
        .u8(0)
        .u32(1)
        .u32(100)
        .msg(sys::MSG_SELECT_IDLECMD);
    assert!(Decision::parse(&msg, &db, &KNOWN).is_err());
}

fn idle_msg() -> RawMessage {
    B::default()
        .u8(0)
        .u32(1)
        .card(100, 0, HAND, 0) // summon
        .u32(0) // spsummon
        .u32(1)
        .card8(101, 0, MZONE, 2) // reposition
        .u32(1)
        .card(100, 0, HAND, 0) // mset
        .u32(1)
        .card(102, 0, HAND, 1) // sset
        .u32(1)
        .card(101, 0, MZONE, 2)
        .u64((101 << 20) | 1)
        .u8(0) // activate
        .u8(1) // to BP
        .u8(1) // to EP
        .u8(1) // can shuffle (not offered)
        .msg(sys::MSG_SELECT_IDLECMD)
}

#[test]
fn idle_command_options_and_responses() {
    let d = parse(&idle_msg());
    assert_eq!(d.kind, DecisionKind::IdleCommand);
    assert_eq!(d.player, 0);
    assert_eq!((d.min, d.max), (1, 1));
    assert_eq!(
        actions(&d),
        vec![
            Action::Summon,
            Action::Reposition,
            Action::SetMonster,
            Action::SetSpellTrap,
            Action::Activate,
            Action::ToBattlePhase,
            Action::ToEndPhase,
        ]
    );
    assert_eq!(d.options[0].label, "Normal Summon Alpha (hand 1)");
    assert_eq!(d.options[3].label, "Set Gamma (hand 2)");
    assert!(
        d.options[4].label.starts_with("Activate Beta"),
        "{:?}",
        labels(&d)
    );
    assert_eq!(
        d.options[1].card,
        Some(CardRef {
            id: CardId(101),
            controller: 0,
            location: MZONE as u32,
            sequence: 2
        })
    );
    assert_eq!(d.options[5].card, None);
    assert_eq!(d.encode(&[0]).unwrap(), i32le(0));
    assert_eq!(d.encode(&[1]).unwrap(), i32le(2));
    assert_eq!(d.encode(&[4]).unwrap(), i32le(5));
    assert_eq!(d.encode(&[5]).unwrap(), i32le(6));
    assert_eq!(d.encode(&[6]).unwrap(), i32le(7));
}

#[test]
fn encode_rejects_wrong_count() {
    let d = parse(&idle_msg());
    assert!(d.encode(&[]).is_err());
    assert!(d.encode(&[0, 1]).is_err());
    assert!(d.encode(&[7]).is_err(), "index out of range");
}

#[test]
fn battle_command_options_and_responses() {
    let msg = B::default()
        .u8(1)
        .u32(1)
        .card(101, 1, MZONE, 0)
        .u64(101 << 20)
        .u8(0)
        .u32(2)
        .card8(100, 1, MZONE, 1)
        .u8(0)
        .card8(101, 1, MZONE, 0)
        .u8(1)
        .u8(1) // to M2
        .u8(0) // to EP
        .msg(sys::MSG_SELECT_BATTLECMD);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::BattleCommand);
    assert_eq!(d.player, 1);
    assert_eq!(
        actions(&d),
        vec![
            Action::Activate,
            Action::Attack,
            Action::Attack,
            Action::ToMainPhase2
        ]
    );
    assert_eq!(d.options[1].label, "Attack with Alpha (Monster Zone 2)");
    assert_eq!(d.encode(&[0]).unwrap(), i32le(0));
    assert_eq!(d.encode(&[2]).unwrap(), i32le((1 << 16) | 1));
    assert_eq!(d.encode(&[3]).unwrap(), i32le(2));
}

#[test]
fn effect_yes_no() {
    let msg = B::default()
        .u8(0)
        .u32(101)
        .u8(0)
        .u8(MZONE)
        .u32(3)
        .u32(1)
        .u64(101 << 20)
        .msg(sys::MSG_SELECT_EFFECTYN);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::EffectYesNo);
    assert_eq!(actions(&d), vec![Action::Yes, Action::No]);
    assert!(d.options[0].label.contains("Beta"), "{:?}", labels(&d));
    assert_eq!(d.options[0].card.as_ref().unwrap().sequence, 3);
    assert_eq!(d.encode(&[0]).unwrap(), i32le(1));
    assert_eq!(d.encode(&[1]).unwrap(), i32le(0));
}

#[test]
fn yes_no() {
    let msg = B::default().u8(1).u64(30).msg(sys::MSG_SELECT_YESNO);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::YesNo);
    assert_eq!(d.player, 1);
    assert_eq!(actions(&d), vec![Action::Yes, Action::No]);
    assert_eq!(d.encode(&[1]).unwrap(), i32le(0));
}

#[test]
fn select_option() {
    let msg = B::default()
        .u8(0)
        .u8(2)
        .u64(101 << 20)
        .u64((101 << 20) | 1)
        .msg(sys::MSG_SELECT_OPTION);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::Option);
    assert_eq!(actions(&d), vec![Action::Pick, Action::Pick]);
    assert_eq!(labels(&d), vec!["Beta effect 1", "Beta effect 2"]);
    assert_eq!(d.encode(&[1]).unwrap(), i32le(1));
}

fn select_card_msg(cancel: u8, min: u32, max: u32) -> RawMessage {
    B::default()
        .u8(0)
        .u8(cancel)
        .u32(min)
        .u32(max)
        .u32(3)
        .card_info(100, 0, HAND, 0, 0)
        .card_info(101, 1, MZONE, 4, 1)
        .card_info(102, 0, GRAVE, 2, 0)
        .msg(sys::MSG_SELECT_CARD)
}

#[test]
fn select_card_picks_indices() {
    let d = parse(&select_card_msg(0, 1, 2));
    assert_eq!(d.kind, DecisionKind::SelectCard);
    assert_eq!((d.min, d.max), (1, 2));
    assert_eq!(actions(&d), vec![Action::Pick; 3]);
    assert!(d.options[1].label.contains("Beta"), "{:?}", labels(&d));
    let mut want = i32le(0);
    want.extend(2u32.to_le_bytes());
    want.extend(0u32.to_le_bytes());
    want.extend(2u32.to_le_bytes());
    assert_eq!(d.encode(&[0, 2]).unwrap(), want);
    assert!(d.encode(&[]).is_err());
    assert!(d.encode(&[0, 1, 2]).is_err());
    assert!(d.encode(&[1, 1]).is_err(), "duplicates");
}

#[test]
fn select_card_with_min_zero_sends_cancel_when_empty() {
    let d = parse(&select_card_msg(1, 0, 1));
    assert_eq!((d.min, d.max), (0, 1));
    assert_eq!(d.encode(&[]).unwrap(), i32le(-1));
}

fn chain_msg(forced: u8) -> RawMessage {
    B::default()
        .u8(0)
        .u8(0) // spe_count
        .u8(forced)
        .u32(0)
        .u32(0) // hint timings
        .u32(1)
        .card_info(101, 0, HAND, 1, 0)
        .u64(101 << 20)
        .u8(0)
        .msg(sys::MSG_SELECT_CHAIN)
}

#[test]
fn select_chain_offers_pass_unless_forced() {
    let d = parse(&chain_msg(0));
    assert_eq!(d.kind, DecisionKind::SelectChain);
    assert_eq!(actions(&d), vec![Action::Chain, Action::PassChain]);
    assert!(d.options[0].label.contains("Beta"));
    assert_eq!(d.encode(&[0]).unwrap(), i32le(0));
    assert_eq!(d.encode(&[1]).unwrap(), i32le(-1));

    let forced = parse(&chain_msg(1));
    assert_eq!(actions(&forced), vec![Action::Chain]);
}

#[test]
fn select_place_lists_free_zones() {
    // Free: own Monster Zone 2, own S/T Zone 1, opponent Monster Zone 3.
    let free = (1u32 << 2) | (1 << 9) | (1 << 19);
    let msg = B::default()
        .u8(0)
        .u8(1)
        .u32(!free)
        .msg(sys::MSG_SELECT_PLACE);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::SelectPlace);
    assert_eq!((d.min, d.max), (1, 1));
    assert_eq!(
        actions(&d),
        vec![
            Action::Place { zone: 1 << 2 },
            Action::Place { zone: 1 << 9 },
            Action::Place { zone: 1 << 19 },
        ]
    );
    assert_eq!(d.encode(&[0]).unwrap(), vec![0, MZONE, 2]);
    assert_eq!(d.encode(&[1]).unwrap(), vec![0, SZONE, 1]);
    assert_eq!(d.encode(&[2]).unwrap(), vec![1, MZONE, 3]);
}

#[test]
fn select_disfield_picks_count_zones() {
    let free = (1u32 << 0) | (1 << 1) | (1 << 24);
    let msg = B::default()
        .u8(1)
        .u8(2)
        .u32(!free)
        .msg(sys::MSG_SELECT_DISFIELD);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::SelectDisfield);
    assert_eq!((d.min, d.max), (2, 2));
    // Player 1's own zones are bits 0-15, the opponent's (player 0) bits 16-31.
    assert_eq!(d.encode(&[0, 2]).unwrap(), vec![1, MZONE, 0, 0, SZONE, 0]);
}

#[test]
fn select_position() {
    let msg = B::default()
        .u8(0)
        .u32(100)
        .u8(0x5)
        .msg(sys::MSG_SELECT_POSITION);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::SelectPosition);
    assert_eq!(actions(&d), vec![Action::Position(1), Action::Position(4)]);
    assert_eq!(d.encode(&[1]).unwrap(), i32le(4));
}

#[test]
fn select_tribute_checks_release_sum() {
    let msg = B::default()
        .u8(0)
        .u8(0)
        .u32(2)
        .u32(2)
        .u32(3)
        .card(100, 0, MZONE, 0)
        .u8(1)
        .card(101, 0, MZONE, 1)
        .u8(2)
        .card(100, 0, MZONE, 2)
        .u8(1)
        .msg(sys::MSG_SELECT_TRIBUTE);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::SelectTribute);
    assert_eq!((d.min, d.max), (1, 2));
    assert_eq!(d.options[0].label, "Tribute Alpha (Monster Zone 1)");
    let mut want = i32le(0);
    want.extend(1u32.to_le_bytes());
    want.extend(1u32.to_le_bytes());
    assert_eq!(d.encode(&[1]).unwrap(), want);
    assert!(d.encode(&[0, 2]).is_ok());
    assert!(d.encode(&[0]).is_err(), "release sum 1 < 2");
}

fn sum_msg(mode: u8, acc: u32, params: &[u32]) -> RawMessage {
    let mut b = B::default().u8(0).u8(mode).u32(acc).u32(1).u32(2).u32(0);
    b = b.u32(params.len() as u32);
    for (i, &p) in params.iter().enumerate() {
        b = b.card_info(100, 0, MZONE, i as u32, 1).u32(p);
    }
    b.msg(sys::MSG_SELECT_SUM)
}

#[test]
fn select_sum_exact() {
    let d = parse(&sum_msg(0, 8, &[4, 4, 3 | (5 << 16)]));
    assert_eq!(d.kind, DecisionKind::SelectSum);
    assert_eq!((d.min, d.max), (1, 2));
    let mut want = i32le(0);
    want.extend(2u32.to_le_bytes());
    want.extend(0u32.to_le_bytes());
    want.extend(1u32.to_le_bytes());
    assert_eq!(d.encode(&[0, 1]).unwrap(), want);
    assert!(d.encode(&[0, 2]).is_err(), "4+3 and 4+5 miss 8");
    assert!(d.encode(&[0]).is_err());
}

#[test]
fn select_sum_at_least() {
    let d = parse(&sum_msg(1, 5, &[3, 3, 6]));
    assert!(d.encode(&[0, 1]).is_ok());
    assert!(d.encode(&[2]).is_ok());
    assert!(d.encode(&[0, 1, 2]).is_err(), "a card could be dropped");
    assert!(d.encode(&[0]).is_err(), "3 < 5");
}

#[test]
fn select_unselect_card() {
    let msg = B::default()
        .u8(0)
        .u8(1) // finishable
        .u8(0) // cancelable
        .u32(1)
        .u32(2)
        .u32(1)
        .card_info(100, 0, HAND, 0, 0)
        .u32(1)
        .card_info(101, 0, HAND, 1, 0)
        .msg(sys::MSG_SELECT_UNSELECT_CARD);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::SelectUnselectCard);
    assert_eq!((d.min, d.max), (1, 1));
    assert_eq!(
        actions(&d),
        vec![Action::Pick, Action::Pick, Action::Finish]
    );
    assert_eq!(
        labels(&d)[..2],
        ["Select Alpha (hand 1)", "Unselect Beta (hand 2)"]
    );
    let mut want = i32le(1);
    want.extend(i32le(1));
    assert_eq!(d.encode(&[1]).unwrap(), want);
    assert_eq!(d.encode(&[2]).unwrap(), i32le(-1));
}

#[test]
fn select_counter_splits_removals() {
    let msg = B::default()
        .u8(0)
        .u16(0x1)
        .u16(2)
        .u32(2)
        .card8(101, 0, MZONE, 0)
        .u16(2)
        .card8(102, 0, SZONE, 1)
        .u16(1)
        .msg(sys::MSG_SELECT_COUNTER);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::SelectCounter);
    assert_eq!(d.options.len(), 3);
    assert_eq!((d.min, d.max), (2, 2));
    assert_eq!(d.encode(&[0, 2]).unwrap(), vec![1, 0, 1, 0]);
    assert_eq!(d.encode(&[0, 1]).unwrap(), vec![2, 0, 0, 0]);
}

fn sort_msg(kind: u32) -> RawMessage {
    let mut b = B::default().u8(0).u32(3);
    for (i, code) in [100u32, 101, 102].into_iter().enumerate() {
        b = b.u32(code).u8(0).u32(HAND as u32).u32(i as u32);
    }
    b.msg(kind)
}

#[test]
fn sort_chain_and_card_send_ranks() {
    let d = parse(&sort_msg(sys::MSG_SORT_CHAIN));
    assert_eq!(d.kind, DecisionKind::SortChain);
    assert_eq!((d.min, d.max), (3, 3));
    // Chosen order: Gamma, Alpha, Beta -> rank of each card in message order.
    assert_eq!(d.encode(&[2, 0, 1]).unwrap(), vec![1, 2, 0]);
    let d = parse(&sort_msg(sys::MSG_SORT_CARD));
    assert_eq!(d.kind, DecisionKind::SortCard);
    assert_eq!(d.encode(&[0, 1, 2]).unwrap(), vec![0, 1, 2]);
}

#[test]
fn announce_race_and_attribute_send_masks() {
    let msg = B::default()
        .u8(0)
        .u8(1)
        .u64(0x3)
        .msg(sys::MSG_ANNOUNCE_RACE);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::AnnounceRace);
    assert_eq!(actions(&d), vec![Action::Announce(1), Action::Announce(2)]);
    assert_eq!(labels(&d), vec!["Warrior", "Spellcaster"]);
    assert_eq!(d.encode(&[1]).unwrap(), 2u64.to_le_bytes().to_vec());

    let msg = B::default()
        .u8(0)
        .u8(2)
        .u32(0x31)
        .msg(sys::MSG_ANNOUNCE_ATTRIB);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::AnnounceAttribute);
    assert_eq!(labels(&d), vec!["EARTH", "LIGHT", "DARK"]);
    assert_eq!((d.min, d.max), (2, 2));
    assert_eq!(d.encode(&[0, 2]).unwrap(), 0x21u32.to_le_bytes().to_vec());
}

#[test]
fn announce_card_filters_known_ids_by_opcodes() {
    const OPCODE_ISTYPE: u64 = 0x4000010200000000;
    // "Declare a monster card name": push TYPE_MONSTER, ISTYPE.
    let msg = B::default()
        .u8(0)
        .u8(2)
        .u64(0x1)
        .u64(OPCODE_ISTYPE)
        .msg(sys::MSG_ANNOUNCE_CARD);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::AnnounceCard);
    // 102 is a Spell; 103 is an alias, not declarable without ALLOW_ALIASES.
    assert_eq!(
        actions(&d),
        vec![Action::Announce(100), Action::Announce(101)]
    );
    assert_eq!(labels(&d), vec!["Alpha", "Beta"]);
    assert_eq!(d.encode(&[1]).unwrap(), i32le(101));
}

#[test]
fn announce_number_sends_index() {
    let msg = B::default()
        .u8(0)
        .u8(3)
        .u64(1)
        .u64(2)
        .u64(3)
        .msg(sys::MSG_ANNOUNCE_NUMBER);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::AnnounceNumber);
    assert_eq!(
        actions(&d),
        vec![
            Action::Announce(1),
            Action::Announce(2),
            Action::Announce(3)
        ]
    );
    assert_eq!(d.encode(&[2]).unwrap(), i32le(2));
}

#[test]
fn rock_paper_scissors() {
    let msg = B::default().u8(1).msg(sys::MSG_ROCK_PAPER_SCISSORS);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::RockPaperScissors);
    assert_eq!(d.player, 1);
    assert_eq!(labels(&d), vec!["Rock", "Paper", "Scissors"]);
    assert_eq!(d.encode(&[1]).unwrap(), i32le(2));
}

#[test]
fn forced_single_option() {
    // Pass-only SelectChain (0 chainable effects).
    let msg = B::default()
        .u8(0)
        .u8(0)
        .u8(0)
        .u32(0)
        .u32(0)
        .u32(0)
        .msg(sys::MSG_SELECT_CHAIN);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::SelectChain);
    assert_eq!(d.options.len(), 1);
    assert_eq!(d.forced(), Some(vec![0]));

    // Non-sort with min == max == options.len() and legal all-indices encoding.
    let all_card_msg = B::default()
        .u8(0)
        .u8(0) // not cancelable
        .u32(2) // min
        .u32(2) // max
        .u32(2) // count
        .card_info(100, 0, HAND, 0, 0)
        .card_info(101, 0, HAND, 1, 0)
        .msg(sys::MSG_SELECT_CARD);
    let d_all = parse(&all_card_msg);
    assert_eq!(d_all.forced(), Some(vec![0, 1]));
}

#[test]
fn not_forced_with_two_options() {
    let d = fixture("select_yesno_34045");
    assert_eq!(d.options.len(), 2);
    assert_eq!(d.forced(), None);
}

#[test]
fn sort_is_never_forced() {
    let mut b = B::default().u8(0).u32(2);
    for (i, code) in [100u32, 101].into_iter().enumerate() {
        b = b.u32(code).u8(0).u32(HAND as u32).u32(i as u32);
    }
    let d = parse(&b.msg(sys::MSG_SORT_CARD));
    assert_eq!(d.kind, DecisionKind::SortCard);
    assert_eq!((d.min, d.max, d.options.len()), (2, 2, 2));
    assert_eq!(d.forced(), None);
}

#[test]
fn illegal_all_indices_is_not_forced() {
    // SelectSum Exact: target 8, min = max = 2, two cards of value 3 (3+3 != 8).
    let msg = B::default()
        .u8(0)
        .u8(0) // Exact
        .u32(8) // acc
        .u32(2) // min
        .u32(2) // max
        .u32(0) // must count
        .u32(2) // selectable count
        .card_info(100, 0, MZONE, 0, 1)
        .u32(3)
        .card_info(101, 0, MZONE, 1, 1)
        .u32(3)
        .msg(sys::MSG_SELECT_SUM);
    let d = parse(&msg);
    assert_eq!(d.kind, DecisionKind::SelectSum);
    assert_eq!((d.min, d.max, d.options.len()), (2, 2, 2));
    assert!(d.encode(&[0, 1]).is_err());
    assert_eq!(d.forced(), None);
}

// ---------------------------------------------------------------------------
// Captured fixtures: decision messages recorded (with YGO_CAPTURE) from Duels
// between Meta Decks; each file is the message id byte followed by its body.

/// Real names and types (from cards.cdb) for the cards the assertions name.
fn fixture_db(dir: &Path) -> CardDb {
    let cards: [(u32, u32, u32, &str); 15] = [
        (64049762, 0, 0x10002, "Blitzclique - Breakaway"),
        (14558127, 0, 0x1021, "Ash Blossom & Joyous Spring"),
        (22912101, 0, 0x21, "Surge Blitzclique"),
        (24088928, 0, 0x21, "Skull Archfiend of Chaos"),
        (24224830, 0, 0x10002, "Called by the Grave"),
        (
            25661743,
            0,
            0x2,
            "Prohibited Power Patron Portal - Terminus",
        ),
        (29301450, 0, 0x4000021, "S:P Little Knight"),
        (42141493, 0, 0x21, "Mulcharmy Fuwalos"),
        (59581480, 0, 0x21, "Elfnote Tinia"),
        (73819701, 68468459, 0x21, "Fallen of the White Dragon"),
        (84211599, 0, 0x2, "Pot of Prosperity"),
        (85976588, 0, 0x21, "Elfnote Fortuna"),
        (93170499, 0, 0x1021, "Jurrac Megalo"),
        (13332685, 0, 0xa1, "Ame no Habakiri no Mitsurugi"),
        (78058681, 0, 0x10002, "Kewl Tune Synchro"),
    ];
    let path = dir.join("fixture.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);",
    )
    .unwrap();
    for (id, alias, kind, name) in cards {
        c.execute(
            "INSERT INTO datas VALUES (?1, 3, ?2, 0, ?3, 0, 0, 4, 1, 1, 0)",
            (id, alias, kind),
        )
        .unwrap();
        c.execute("INSERT INTO texts VALUES (?1, ?2, '')", (id, name))
            .unwrap();
    }
    CardDb::open(&path).unwrap()
}

fn fixture_with(name: &str, known: &[CardId]) -> Decision {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/decisions")
        .join(format!("{name}.bin"));
    let bytes = std::fs::read(&path).unwrap();
    let msg = RawMessage {
        kind: bytes[0],
        body: bytes[1..].to_vec(),
    };
    let dir = tempfile::tempdir().unwrap();
    let db = fixture_db(dir.path());
    let d = Decision::parse(&msg, &db, known)
        .unwrap()
        .expect("a decision");
    assert_distinct_labels(&d);
    d
}

#[test]
fn every_captured_fixture_has_distinct_labels() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/decisions");
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let stem = name.strip_suffix(".bin").expect("only .bin fixtures");
        fixture(stem); // asserts distinct labels
        count += 1;
    }
    assert!(count >= 18, "{count} fixtures");
}

#[test]
fn same_card_in_different_places_gets_different_labels() {
    // Two copies of one card in the GY, and one as material of a monster.
    let msg = B::default()
        .u8(0)
        .u8(0)
        .u32(1)
        .u32(1)
        .u32(3)
        .card_info(101, 0, GRAVE, 6, 0)
        .card_info(101, 0, GRAVE, 11, 0)
        .card_info(101, 1, 0x80 | MZONE, 2, 1)
        .msg(sys::MSG_SELECT_CARD);
    let d = parse(&msg);
    assert_eq!(
        labels(&d),
        vec![
            "Beta (GY 7)",
            "Beta (GY 12)",
            "Beta (opponent's material 2 of Monster Zone 3)"
        ]
    );
    // Identical places (the same effect offered twice) are numbered.
    let msg = B::default()
        .u8(0)
        .u8(0)
        .u8(0)
        .u32(0)
        .u32(0)
        .u32(2)
        .card_info(101, 0, GRAVE, 0, 0)
        .u64(101 << 20)
        .u8(0)
        .card_info(101, 0, GRAVE, 0, 0)
        .u64(101 << 20)
        .u8(0)
        .msg(sys::MSG_SELECT_CHAIN);
    let d = parse(&msg);
    assert_eq!(
        labels(&d)[..2],
        [
            "Chain Beta effect 1 (GY 1)",
            "Chain Beta effect 1 (GY 1) #2"
        ]
    );
}

fn fixture(name: &str) -> Decision {
    fixture_with(name, &[])
}

/// `[i32 0][u32 n][u32 index]*`, the card-list response.
fn cards_response(indices: &[u32]) -> Vec<u8> {
    let mut out = i32le(0);
    out.extend((indices.len() as u32).to_le_bytes());
    for i in indices {
        out.extend(i.to_le_bytes());
    }
    out
}

#[test]
fn captured_idle_command() {
    let d = fixture("select_idlecmd_25036");
    assert_eq!((d.kind, d.player), (DecisionKind::IdleCommand, 1));
    assert_eq!(
        actions(&d),
        vec![
            Action::SetSpellTrap,
            Action::SetSpellTrap,
            Action::SetSpellTrap,
            Action::Activate,
            Action::ToBattlePhase,
            Action::ToEndPhase,
        ]
    );
    assert_eq!(d.options[1].label, "Set Called by the Grave (hand 2)");
    assert!(d.options[3]
        .label
        .starts_with("Activate Prohibited Power Patron Portal - Terminus effect 1"));
    assert_eq!(d.encode(&[1]).unwrap(), i32le((1 << 16) | 4));
    assert_eq!(d.encode(&[3]).unwrap(), i32le(5));
    assert_eq!(d.encode(&[5]).unwrap(), i32le(7));
}

#[test]
fn captured_battle_command() {
    let d = fixture("select_battlecmd_37441");
    assert_eq!(d.kind, DecisionKind::BattleCommand);
    assert_eq!(
        actions(&d),
        vec![Action::Attack, Action::ToMainPhase2, Action::ToEndPhase]
    );
    assert_eq!(
        d.options[0].label,
        "Attack with Mulcharmy Fuwalos (Monster Zone 1)"
    );
    assert_eq!(d.encode(&[0]).unwrap(), i32le(1));
    assert_eq!(d.encode(&[2]).unwrap(), i32le(3));
}

#[test]
fn captured_effect_yes_no() {
    let d = fixture("select_effectyn_31331");
    assert_eq!(d.kind, DecisionKind::EffectYesNo);
    assert_eq!(
        d.options[0].card,
        Some(CardRef {
            id: CardId(73819701),
            controller: 1,
            location: MZONE as u32,
            sequence: 2
        })
    );
    assert!(d.options[0].label.contains("Fallen of the White Dragon"));
    assert_eq!(d.encode(&[0]).unwrap(), i32le(1));
}

#[test]
fn captured_yes_no() {
    let d = fixture("select_yesno_34045");
    assert_eq!(d.kind, DecisionKind::YesNo);
    assert!(
        d.options[0].label.contains("Elfnote Tinia effect"),
        "{:?}",
        labels(&d)
    );
    assert_eq!(d.encode(&[1]).unwrap(), i32le(0));
}

#[test]
fn captured_option() {
    let d = fixture("select_option_5806");
    assert_eq!(d.kind, DecisionKind::Option);
    assert_eq!(d.options.len(), 2);
    assert_eq!(d.encode(&[1]).unwrap(), i32le(1));
}

#[test]
fn captured_select_card() {
    let d = fixture("select_card_11760");
    assert_eq!(d.kind, DecisionKind::SelectCard);
    assert_eq!((d.min, d.max), (1, 1));
    assert_eq!(
        labels(&d),
        vec![
            "Elfnote Tinia (Monster Zone 2)",
            "Elfnote Fortuna (Monster Zone 4)"
        ]
    );
    assert_eq!(d.encode(&[1]).unwrap(), cards_response(&[1]));
}

#[test]
fn captured_select_chain() {
    let d = fixture("select_chain_16610");
    assert_eq!(d.kind, DecisionKind::SelectChain);
    assert_eq!(d.options.len(), 8);
    assert_eq!(d.options[7].action, Action::PassChain);
    assert!(d.options[2].label.starts_with("Chain Surge Blitzclique"));
    // The same card three times in the GY, told apart by GY position.
    assert_eq!(
        d.options[0].label,
        "Chain Blitzclique - Breakaway effect 2 (GY 7)"
    );
    assert_eq!(
        d.options[1].label,
        "Chain Blitzclique - Breakaway effect 2 (GY 12)"
    );
    assert_eq!(d.options[0].card.unwrap().location, GRAVE as u32);
    assert_eq!(d.encode(&[2]).unwrap(), i32le(2));
    assert_eq!(d.encode(&[7]).unwrap(), i32le(-1));
}

#[test]
fn captured_select_place() {
    let d = fixture("select_place_10007");
    assert_eq!((d.kind, d.player), (DecisionKind::SelectPlace, 1));
    assert_eq!(
        actions(&d),
        (1..5)
            .map(|s| Action::Place { zone: 1 << s })
            .collect::<Vec<_>>()
    );
    assert_eq!(d.options[0].label, "Your Monster Zone 2");
    assert_eq!(d.encode(&[0]).unwrap(), vec![1, MZONE, 1]);
}

#[test]
fn captured_select_disfield() {
    // Flag 0xffffffe1: only the player's Monster Zones 2-5 are free.
    let d = fixture("select_disfield_94494");
    assert_eq!((d.kind, d.player), (DecisionKind::SelectDisfield, 0));
    assert_eq!((d.min, d.max), (1, 1));
    assert_eq!(
        actions(&d),
        (1..5)
            .map(|s| Action::Place { zone: 1 << s })
            .collect::<Vec<_>>()
    );
    assert_eq!(d.encode(&[3]).unwrap(), vec![0, MZONE, 4]);
}

#[test]
fn captured_select_position() {
    let d = fixture("select_position_31255");
    assert_eq!(d.kind, DecisionKind::SelectPosition);
    assert_eq!(actions(&d), vec![Action::Position(1), Action::Position(4)]);
    assert!(d.options[0].label.starts_with("Skull Archfiend of Chaos"));
    assert_eq!(d.encode(&[1]).unwrap(), i32le(4));
}

#[test]
fn captured_select_tribute() {
    let d = fixture("select_tribute_12795");
    assert_eq!(d.kind, DecisionKind::SelectTribute);
    assert_eq!((d.min, d.max, d.options.len()), (2, 2, 5));
    assert_eq!(d.options[0].label, "Tribute Jurrac Megalo (Monster Zone 1)");
    assert_eq!(d.options[3].label, "Tribute Jurrac Megalo (Monster Zone 5)");
    assert_eq!(d.encode(&[0, 4]).unwrap(), cards_response(&[0, 4]));
    assert!(d.encode(&[0]).is_err());
}

#[test]
fn captured_select_sum() {
    // "At least 8" mode, values [8, 4, 6, 6, 4, 1, 1, 7, 7, 4, 8].
    let d = fixture("select_sum_22179");
    assert_eq!(d.kind, DecisionKind::SelectSum);
    assert_eq!(d.options.len(), 11);
    assert!(d.options[0]
        .label
        .starts_with("Ame no Habakiri no Mitsurugi (hand 3)"));
    assert_eq!(d.encode(&[0]).unwrap(), cards_response(&[0]));
    assert_eq!(d.encode(&[1, 2]).unwrap(), cards_response(&[1, 2]));
    assert!(d.encode(&[5]).is_err(), "1 < 8");
    assert!(d.encode(&[0, 1]).is_err(), "the 4 is superfluous");
}

#[test]
fn captured_select_unselect_card() {
    let d = fixture("select_unselect_card_47862");
    assert_eq!(d.kind, DecisionKind::SelectUnselectCard);
    assert_eq!(d.options.len(), 3, "not finishable: no Finish option");
    assert_eq!(
        d.options[0].label,
        "Select S:P Little Knight (Monster Zone 1)"
    );
    let mut want = i32le(1);
    want.extend(i32le(2));
    assert_eq!(d.encode(&[2]).unwrap(), want);
}

#[test]
fn captured_sort_card() {
    let d = fixture("sort_card_28944");
    assert_eq!(d.kind, DecisionKind::SortCard);
    assert_eq!(d.options[0].label, "Pot of Prosperity (opponent's Deck 1)");
    assert_eq!(d.encode(&[1, 0]).unwrap(), vec![1, 0]);
}

#[test]
fn captured_announce_race_and_attribute() {
    let d = fixture("announce_race_35381");
    assert_eq!(d.kind, DecisionKind::AnnounceRace);
    assert_eq!(d.options.len(), 26);
    assert_eq!(d.encode(&[0]).unwrap(), 1u64.to_le_bytes().to_vec());
    let d = fixture("announce_attrib_45118");
    assert_eq!(d.kind, DecisionKind::AnnounceAttribute);
    assert_eq!(labels(&d)[5], "DARK");
    assert_eq!(d.encode(&[5]).unwrap(), 0x20u32.to_le_bytes().to_vec());
}

#[test]
fn captured_announce_card() {
    // The filter names 11 codes (ISCODE ... OR ...); of the known ids only
    // Ash Blossom and Mulcharmy Fuwalos are among them.
    let known = [CardId(84211599), CardId(42141493), CardId(14558127)];
    let d = fixture_with("announce_card_32292", &known);
    assert_eq!(d.kind, DecisionKind::AnnounceCard);
    assert_eq!(
        labels(&d),
        vec!["Ash Blossom & Joyous Spring", "Mulcharmy Fuwalos"]
    );
    assert_eq!(d.encode(&[1]).unwrap(), i32le(42141493));
}

#[test]
fn captured_announce_number() {
    let d = fixture("announce_number_31344");
    assert_eq!(d.kind, DecisionKind::AnnounceNumber);
    assert_eq!(actions(&d), vec![Action::Announce(3), Action::Announce(6)]);
    assert_eq!(d.encode(&[1]).unwrap(), i32le(1));
}

// ---------------------------------------------------------------------------
// Data-gated driver: plays Duels between real Meta Decks, answering every
// decision with a random valid choice, and fails on any MSG_RETRY (an
// encoding the engine rejected). Set YGO_CAPTURE=dir to save the decision
// messages it sees as fixtures; YGO_DUELS sets the number of Duels.

mod driver {
    use super::*;
    use jev_yugioh::data::deck::{Deck, ScriptDir};
    use jev_yugioh::data::meta_decks::MetaDeck;
    use jev_yugioh::duel::{DuelOutcome, DuelSession, SessionError, Step};
    use jev_yugioh::engine::{EngineError, ThreadedEngine};
    use rand_chacha::rand_core::{RngCore, SeedableRng};
    use rand_chacha::ChaCha8Rng;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    const MAX_DECISIONS: usize = 20_000;
    /// Some card scripts can send ocgcore into a loop that never returns
    /// from `OCG_DuelProcess`; such a Duel is abandoned (its worker detaches).
    const DUEL_TIMEOUT: Duration = Duration::from_secs(120);

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn env_usize(name: &str, default: usize) -> usize {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    fn below(rng: &mut ChaCha8Rng, n: usize) -> usize {
        (rng.next_u64() % n as u64) as usize
    }

    /// A random choice the encoder accepts.
    fn choose(d: &Decision, rng: &mut ChaCha8Rng) -> Vec<usize> {
        for _ in 0..5000 {
            let k = d.min + below(rng, d.max - d.min + 1);
            let mut idx: Vec<usize> = (0..d.options.len()).collect();
            for i in 0..k {
                let j = i + below(rng, idx.len() - i);
                idx.swap(i, j);
            }
            idx.truncate(k);
            if d.encode(&idx).is_ok() {
                return idx;
            }
        }
        panic!("no valid choice found for {d:#?}");
    }

    #[derive(Debug, PartialEq)]
    enum End {
        Win,
        EngineStopped,
        DecisionCap,
        Timeout,
    }

    #[test]
    #[ignore = "needs data/cards.cdb, vendor/CardScripts and data/meta_decks.jsonl; run with -- --ignored"]
    fn meta_deck_duels_accept_every_response() {
        let trace = std::env::var_os("YGO_TRACE").is_some();
        let db = Arc::new(CardDb::open(&root().join("data/cards.cdb")).unwrap());
        let scripts = Arc::new(ScriptDir::new(root().join("vendor/CardScripts")));
        let text = std::fs::read_to_string(root().join("data/meta_decks.jsonl")).unwrap();
        let decks: Vec<Deck> = text
            .lines()
            .map(|l| serde_json::from_str::<MetaDeck>(l).unwrap().deck)
            .filter(|d| d.check_playable(&db, &scripts).is_empty())
            .collect();
        assert!(decks.len() > 10, "only {} playable Meta Decks", decks.len());
        let first = env_usize("YGO_FIRST_DUEL", 0);
        let duels = env_usize("YGO_DUELS", 10);

        let mut ends: BTreeMap<String, usize> = BTreeMap::new();
        let mut kinds: BTreeMap<DecisionKind, usize> = BTreeMap::new();
        let mut hung = Vec::new();
        for i in first..first + duels {
            let seed = i as u64;
            // Spread the pairs over the whole list.
            let a = &decks[(i * 97) % decks.len()];
            let b = &decks[(i * 97 + decks.len() / 2 + 1) % decks.len()];
            let known: Vec<CardId> = [a, b]
                .into_iter()
                .flat_map(|d| d.main.iter().chain(&d.extra).copied())
                .collect();
            let engine = match ThreadedEngine::spawn_duel(
                DUEL_TIMEOUT,
                Arc::clone(&db),
                Arc::clone(&scripts),
                [a.clone(), b.clone()],
                seed,
            ) {
                Ok(e) => e,
                Err(EngineError::Timeout) => {
                    eprintln!("seed {seed}: engine did not start within {DUEL_TIMEOUT:?}");
                    hung.push(i);
                    continue;
                }
                Err(e) => panic!("seed {seed}: engine startup failed: {e}"),
            };

            let mut session = DuelSession::new(engine, &db, known);
            let mut rng = ChaCha8Rng::seed_from_u64(seed);
            let mut last: Option<(Decision, Vec<usize>)> = None;
            let mut end = End::DecisionCap;
            for step in 0..MAX_DECISIONS {
                match session.next() {
                    Ok(Step::Pending(pending)) => {
                        if pending.is_retry() {
                            panic!("MSG_RETRY (seed {seed}) after {last:#?}");
                        }
                        let decision = pending.decision();
                        assert_distinct_labels(decision);
                        *kinds.entry(decision.kind).or_default() += 1;
                        let chosen = choose(decision, &mut rng);
                        if trace {
                            let picked: Vec<&str> = chosen
                                .iter()
                                .map(|&idx| decision.options[idx].label.as_str())
                                .collect();
                            eprintln!(
                                "{step} p{} {:?}: {picked:?}",
                                decision.player, decision.kind
                            );
                        }
                        last = Some((decision.clone(), chosen.clone()));
                        pending.answer(&chosen).unwrap();
                    }
                    Ok(Step::Ended(DuelOutcome::Win { .. } | DuelOutcome::Draw)) => {
                        eprintln!("seed {seed}: MSG_WIN after {step} decisions");
                        end = End::Win;
                        break;
                    }
                    Ok(Step::Ended(DuelOutcome::Aborted { reason }))
                        if reason == "engine ended without a winner" =>
                    {
                        end = End::EngineStopped;
                        break;
                    }
                    Ok(Step::Ended(DuelOutcome::Aborted { reason })) => {
                        panic!("seed {seed}: unexpected abort ({reason}) after {last:#?}");
                    }
                    Err(SessionError::Engine(EngineError::Timeout)) => {
                        eprintln!("seed {seed}: engine did not return within {DUEL_TIMEOUT:?}");
                        hung.push(i);
                        end = End::Timeout;
                        break;
                    }
                    Err(e) => panic!("seed {seed}: session error ({e}) after {last:#?}"),
                }
            }
            if end != End::Timeout {
                *ends.entry(format!("{end:?}")).or_default() += 1;
            }
        }
        eprintln!("duels {duels}: {ends:?}, engine hangs at seeds {hung:?}");
        eprintln!("decisions by kind: {kinds:?}");
        assert_eq!(
            ends.get("DecisionCap"),
            None,
            "every Duel that returns must end"
        );
    }
}
