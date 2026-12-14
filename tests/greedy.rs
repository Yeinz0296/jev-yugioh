//! GreedyPilot rules on hand-built Decisions (byte layouts as in
//! `vendor/ygopro-core/playerop.cpp`).

use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::engine::board::Board;
use jev_yugioh::engine::decision::{Action, Decision};
use jev_yugioh::engine::RawMessage;
use jev_yugioh::pilot::{DecisionView, GreedyPilot, Pilot};
use ocg_sys as sys;
use rusqlite::Connection;
use std::path::Path;

const HAND: u8 = 0x02;
const MZONE: u8 = 0x04;

/// 100 Alpha ATK 1000, 101 Beta ATK 1800, 102 Gamma Spell, 103 Delta ATK 2500.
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
         INSERT INTO datas VALUES (103, 3, 0, 0, 17, 2500, 1000, 7, 8, 32, 0);
         INSERT INTO texts VALUES (100, 'Alpha', '');
         INSERT INTO texts VALUES (101, 'Beta', '');
         INSERT INTO texts VALUES (102, 'Gamma', '');
         INSERT INTO texts VALUES (103, 'Delta', '');",
    )
    .unwrap();
    CardDb::open(&path).unwrap()
}

const KNOWN: [CardId; 4] = [CardId(100), CardId(101), CardId(102), CardId(103)];

#[derive(Default)]
struct B(Vec<u8>);

impl B {
    fn u8(mut self, v: u8) -> B {
        self.0.push(v);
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
    fn card(self, code: u32, con: u8, loc: u8, seq: u32) -> B {
        self.u32(code).u8(con).u8(loc).u32(seq)
    }
    fn card8(self, code: u32, con: u8, loc: u8, seq: u8) -> B {
        self.u32(code).u8(con).u8(loc).u8(seq)
    }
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

/// Parses `msg`, asks a GreedyPilot, and returns the chosen option's action
/// plus the picks.
fn ask(msg: &RawMessage) -> (Decision, Vec<usize>) {
    let dir = tempfile::tempdir().unwrap();
    let db = mini_db(dir.path());
    let decision = Decision::parse(msg, &db, &KNOWN).unwrap().unwrap();
    let mut pilot = GreedyPilot::new(&db);
    let board = Board::default();
    let view = DecisionView {
        decision: &decision,
        turn: 1,
        phase: 0,
        life_points: [8000, 8000],
        me: decision.player,
        board: &board,
        prompt: None,
    };
    let choice = pilot.decide(&view).unwrap();
    // The answer must be one the engine would accept.
    decision.encode(&choice.picks).unwrap();
    assert_eq!(
        choice.picks,
        pilot.decide(&view).unwrap().picks,
        "deterministic"
    );
    (decision, choice.picks)
}

fn chosen_action(msg: &RawMessage) -> Action {
    let (d, picks) = ask(msg);
    assert_eq!(picks.len(), 1);
    d.options[picks[0]].action.clone()
}

/// Idle command with the given counts of summon / spsummon / mset / sset /
/// activate options and the two phase buttons.
fn idle(counts: [u32; 5], to_bp: bool, to_ep: bool) -> RawMessage {
    // Build in engine order: summon, spsummon, repos, mset, sset, activate.
    let mut b = B::default().u8(0);
    let [summon, spsummon, mset, sset, activate] = counts;
    b = b.u32(summon);
    for s in 0..summon {
        b = b.card(100, 0, HAND, s);
    }
    b = b.u32(spsummon);
    for s in 0..spsummon {
        b = b.card(101, 0, HAND, s + 5);
    }
    b = b.u32(0); // reposition
    b = b.u32(mset);
    for s in 0..mset {
        b = b.card(100, 0, HAND, s + 6);
    }
    b = b.u32(sset);
    for s in 0..sset {
        b = b.card(102, 0, HAND, s + 7);
    }
    b = b.u32(activate);
    for s in 0..activate {
        b = b.card(101, 0, MZONE, s).u64((101 << 20) | 1).u8(0);
    }
    b.u8(to_bp as u8)
        .u8(to_ep as u8)
        .u8(0)
        .msg(sys::MSG_SELECT_IDLECMD)
}

#[test]
fn prefers_special_summon_over_summon() {
    assert_eq!(
        chosen_action(&idle([1, 1, 1, 1, 1], true, true)),
        Action::SpecialSummon
    );
}

#[test]
fn idle_rule_order() {
    assert_eq!(
        chosen_action(&idle([1, 0, 1, 1, 1], true, true)),
        Action::Summon
    );
    assert_eq!(
        chosen_action(&idle([0, 0, 1, 1, 1], true, true)),
        Action::Activate
    );
    // Set Monster only when no Summon is offered.
    assert_eq!(
        chosen_action(&idle([0, 0, 1, 1, 0], true, true)),
        Action::SetMonster
    );
    assert_eq!(
        chosen_action(&idle([0, 0, 0, 1, 0], true, true)),
        Action::SetSpellTrap
    );
    assert_eq!(
        chosen_action(&idle([0, 0, 0, 0, 0], true, true)),
        Action::ToBattlePhase
    );
    assert_eq!(
        chosen_action(&idle([0, 0, 0, 0, 0], false, true)),
        Action::ToEndPhase
    );
}

fn battle(attackers: &[(u32, u8)], to_m2: bool, to_ep: bool) -> RawMessage {
    let mut b = B::default().u8(0).u32(0).u32(attackers.len() as u32);
    for (s, &(code, direct)) in attackers.iter().enumerate() {
        b = b.card8(code, 0, MZONE, s as u8).u8(direct);
    }
    b.u8(to_m2 as u8)
        .u8(to_ep as u8)
        .msg(sys::MSG_SELECT_BATTLECMD)
}

#[test]
fn attacks_lowest_atk_target_with_highest_atk() {
    // Attackers Alpha 1000, Delta 2500, Beta 1800: Delta attacks.
    let msg = battle(&[(100, 0), (103, 0), (101, 0)], true, true);
    let (d, picks) = ask(&msg);
    assert_eq!(
        d.options[picks[0]].label,
        "Attack with Delta (Monster Zone 2)"
    );

    // Target selection among the opponent's monsters: Alpha (1000) is the lowest.
    let msg = B::default()
        .u8(0)
        .u8(0)
        .u32(1)
        .u32(1)
        .u32(3)
        .card_info(101, 1, MZONE, 0, 1)
        .card_info(100, 1, MZONE, 1, 1)
        .card_info(103, 1, MZONE, 2, 1)
        .msg(sys::MSG_SELECT_CARD);
    assert_eq!(ask(&msg).1, vec![1]);
}

#[test]
fn battle_without_attackers_moves_on() {
    assert_eq!(
        chosen_action(&battle(&[], true, true)),
        Action::ToMainPhase2
    );
    assert_eq!(chosen_action(&battle(&[], false, true)), Action::ToEndPhase);
}

#[test]
fn direct_attack_is_accepted() {
    let msg = B::default().u8(0).u64(31).msg(sys::MSG_SELECT_YESNO);
    assert_eq!(chosen_action(&msg), Action::Yes);
}

#[test]
fn chain_when_offered_otherwise_first_option() {
    let msg = B::default()
        .u8(0)
        .u8(0) // spe_count
        .u8(0) // forced
        .u32(0)
        .u32(0)
        .u32(1)
        .card_info(101, 0, HAND, 1, 0)
        .u64(101 << 20)
        .u8(0)
        .msg(sys::MSG_SELECT_CHAIN);
    assert_eq!(chosen_action(&msg), Action::Chain);
}

#[test]
fn multi_pick_returns_min_options() {
    let msg = B::default()
        .u8(0)
        .u8(0)
        .u32(2)
        .u32(3)
        .u32(3)
        .card_info(100, 0, HAND, 0, 0)
        .card_info(101, 0, HAND, 1, 0)
        .card_info(102, 0, HAND, 2, 0)
        .msg(sys::MSG_SELECT_CARD);
    assert_eq!(ask(&msg).1, vec![0, 1]);
}
