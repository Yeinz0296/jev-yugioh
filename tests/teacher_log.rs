//! Tests for the opt-in per-side Teacher Log (Candidate 2: TeacherLog / TeacherSink).
//! All default tests run offline with FakeJev and ScriptedEngine.

use anyhow::Result;
use assert_cmd::Command;
use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::duel::{play_duel_with_engine, DuelOutcome, DuelRecord, DuelStart};
use jev_yugioh::engine::board::{Board, CardState};
use jev_yugioh::engine::decision::Decision;
use jev_yugioh::engine::{RawMessage, ScriptedEngine};
use jev_yugioh::jev::{wire_body, FakeJev, JevApi, JevRequest, JevResponse};
use jev_yugioh::pilot::{
    teacher_log_path, DecisionView, GreedyPilot, JevPilot, Pilot, PilotProfile, TeacherLog,
};
use ocg_sys as sys;
use predicates::prelude::*;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn make_db(cards: &[(u32, &str, &str)]) -> (tempfile::TempDir, CardDb) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);",
    )
    .unwrap();
    c.execute_batch("BEGIN").unwrap();
    for &(id, name, desc) in cards {
        c.execute(
            "INSERT INTO datas VALUES (?1, 3, 0, 0, 33, 2000, 1500, 4, 1, 1, 0)",
            [id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO texts(id, name, desc) VALUES (?1, ?2, ?3)",
            rusqlite::params![id, name, desc],
        )
        .unwrap();
    }
    c.execute_batch("COMMIT").unwrap();
    let db = CardDb::open(&path).unwrap();
    (dir, db)
}

fn select_card_msg(ids: &[u32], cancelable: bool, min: u32, max: u32) -> RawMessage {
    let mut body = vec![0u8 /* player 0 */, u8::from(cancelable)];
    body.extend_from_slice(&min.to_le_bytes());
    body.extend_from_slice(&max.to_le_bytes());
    body.extend_from_slice(&(ids.len() as u32).to_le_bytes());
    for (i, &id) in ids.iter().enumerate() {
        body.extend_from_slice(&id.to_le_bytes());
        body.push(0);
        body.push(sys::LOCATION_HAND as u8);
        body.extend_from_slice(&(i as u32).to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
    }
    RawMessage {
        kind: sys::MSG_SELECT_CARD as u8,
        body,
    }
}

fn select_card_decision(
    db: &CardDb,
    ids: &[u32],
    cancelable: bool,
    min: u32,
    max: u32,
) -> Decision {
    Decision::parse(&select_card_msg(ids, cancelable, min, max), db, &[])
        .unwrap()
        .unwrap()
}

fn view_for<'a>(decision: &'a Decision, board: &'a Board) -> DecisionView<'a> {
    DecisionView {
        decision,
        turn: 3,
        phase: 0x04, // Main Phase 1
        life_points: [8000, 7500],
        me: decision.player,
        board,
        prompt: None,
    }
}

fn choice_resp(id: &str, probs: &[(&str, f64)], tokens: u64) -> JevResponse {
    let mut prob_map = Map::new();
    let mut best_label = "";
    let mut best_p = -1.0;
    for &(label, p) in probs {
        prob_map.insert(label.to_string(), json!(p));
        if p > best_p {
            best_p = p;
            best_label = label;
        }
    }
    let mut answers = Map::new();
    answers.insert(
        id.to_string(),
        json!({
            "type": "choice",
            "choice": best_label,
            "probabilities": Value::Object(prob_map),
        }),
    );
    JevResponse {
        answers,
        input_tokens: tokens,
    }
}

fn noul_resp(probs: &[f64], tokens: u64) -> JevResponse {
    let mut answers = Map::new();
    for (i, &p) in probs.iter().enumerate() {
        answers.insert(format!("o{i}"), json!({"type": "noul", "noul": p}));
    }
    JevResponse {
        answers,
        input_tokens: tokens,
    }
}

fn parse_jsonl(buf: &[u8]) -> Vec<Value> {
    std::str::from_utf8(buf)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn pass_only_chain(player: u8) -> RawMessage {
    let mut body = vec![player, 0, 0];
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    RawMessage {
        kind: sys::MSG_SELECT_CHAIN as u8,
        body,
    }
}

/// Recording `JevApi` double that captures every raw `JevRequest` before delegating.
struct RecordingJev {
    inner: FakeJev,
    captured: Arc<Mutex<Vec<JevRequest>>>,
}

impl RecordingJev {
    fn new(inner: FakeJev) -> (Self, Arc<Mutex<Vec<JevRequest>>>) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        (
            RecordingJev {
                inner,
                captured: Arc::clone(&captured),
            },
            captured,
        )
    }
}

impl JevApi for RecordingJev {
    fn ask(&mut self, req: &JevRequest) -> Result<JevResponse> {
        self.captured.lock().unwrap().push(req.clone());
        self.inner.ask(req)
    }
}

/// Shared in-memory `Write` buffer so `Drop` output can be inspected after `TeacherLog` is dropped.
#[derive(Clone)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl SharedBuf {
    fn new() -> Self {
        SharedBuf(Arc::new(Mutex::new(Vec::new())))
    }

    fn bytes(&self) -> Vec<u8> {
        self.0.lock().unwrap().clone()
    }
}

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn no_flag_writes_nothing_and_log_is_unchanged() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 1);
    let resp = choice_resp(
        "pick",
        &[
            (&d.options[0].label, 0.2),
            (&d.options[1].label, 0.5),
            (&d.options[2].label, 0.3),
        ],
        210,
    );

    let run = |with_teacher: bool| -> Vec<u8> {
        let fake = FakeJev::new(vec![Ok(resp.clone())]);
        let mut p0 = JevPilot::new(fake, &db, PilotProfile::casual(), 17);
        let tlog = if with_teacher {
            let log = TeacherLog::start(Vec::new(), 17);
            p0 = p0.with_teacher_sink(log.sink());
            Some(log)
        } else {
            None
        };
        let mut p1 = GreedyPilot::new(&db);
        let engine = ScriptedEngine::from_batches(vec![
            vec![select_card_msg(&[100, 101, 102], false, 1, 1)],
            vec![RawMessage {
                kind: sys::MSG_WIN as u8,
                body: vec![0, 1],
            }],
        ]);
        let start = DuelStart {
            seed: 17,
            deck_sizes: [(40, 0), (40, 0)],
            pilots: ["jev".into(), "greedy".into()],
        };
        let record = DuelRecord::start(Vec::new(), None, &start).unwrap();
        let (result, buf) =
            play_duel_with_engine(Ok(engine), &db, vec![], [&mut p0, &mut p1], record).unwrap();
        if let Some(log) = tlog {
            let _ = log.finish(&result).unwrap();
        }
        buf
    };

    assert_eq!(run(false), run(true));
}

#[test]
fn exchange_request_is_exactly_what_was_sent() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 1);
    let resp = choice_resp(
        "pick",
        &[
            (&d.options[0].label, 0.1),
            (&d.options[1].label, 0.7),
            (&d.options[2].label, 0.2),
        ],
        345,
    );

    let (rec, captured) = RecordingJev::new(FakeJev::new(vec![Ok(resp.clone())]));
    let tlog = TeacherLog::start(Vec::new(), 9);
    let mut pilot =
        JevPilot::new(rec, &db, PilotProfile::sharp(), 9).with_teacher_sink(tlog.sink());
    let _ = pilot.decide(&view_for(&d, &board)).unwrap();

    let end = jev_yugioh::duel::DuelResult {
        outcome: DuelOutcome::Win {
            winner: 0,
            reason: 1,
        },
        turns: 3,
        decisions: 1,
    };
    let bytes = tlog.finish(&end).unwrap();
    let lines = parse_jsonl(&bytes);
    assert_eq!(lines.len(), 2);

    let ex = &lines[0]["exchange"];
    assert_eq!(ex["seed"], 9);
    assert_eq!(ex["player"], 0);
    assert_eq!(ex["turn"], 3);
    assert_eq!(ex["phase"], "Main Phase 1");
    assert_eq!(ex["kind"], "SelectCard");
    assert_eq!(ex["plan"], "one");
    assert_eq!(ex["picks"], json!([1]));
    assert_eq!(ex["effect"], Value::Null);

    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let calls = ex["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["request"], wire_body(&captured[0]));
    assert_eq!(calls[0]["answers"], Value::Object(resp.answers));
    assert_eq!(calls[0]["input_tokens"], 345);

    // Request object holds only model, state, questions (never headers or API keys).
    let req_keys: Vec<&str> = calls[0]["request"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(req_keys, vec!["model", "state", "questions"]);
}

#[test]
fn answers_are_complete() {
    let cards: Vec<(u32, String, String)> = (1..=7)
        .map(|i| (100 + i, format!("Card {i}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=7).map(|i| 100 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 1);

    let probs: Vec<(&str, f64)> = vec![
        (&d.options[0].label, 0.30),
        (&d.options[1].label, 0.25),
        (&d.options[2].label, 0.15),
        (&d.options[3].label, 0.10),
        (&d.options[4].label, 0.08),
        (&d.options[5].label, 0.07),
        (&d.options[6].label, 0.05),
    ];
    let fake = FakeJev::new(vec![Ok(choice_resp("pick", &probs, 200))]);
    let tlog = TeacherLog::start(Vec::new(), 1);
    let mut pilot =
        JevPilot::new(fake, &db, PilotProfile::sharp(), 1).with_teacher_sink(tlog.sink());
    let _ = pilot.decide(&view_for(&d, &board)).unwrap();

    let end = jev_yugioh::duel::DuelResult {
        outcome: DuelOutcome::Draw,
        turns: 3,
        decisions: 1,
    };
    let bytes = tlog.finish(&end).unwrap();
    let lines = parse_jsonl(&bytes);
    let logged_probs = lines[0]["exchange"]["calls"][0]["answers"]["pick"]["probabilities"]
        .as_object()
        .unwrap();
    assert_eq!(logged_probs.len(), 7);
    for opt in &d.options {
        assert!(
            logged_probs.contains_key(&opt.label),
            "missing '{}' in teacher answers",
            opt.label
        );
    }
}

#[test]
fn chunked_decision_has_two_calls() {
    let cards: Vec<(u32, String, String)> = (1..=260)
        .map(|i| (1000 + i, format!("Card {i:03}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=260).map(|i| 1000 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 1);

    let label_a = d.options[0].label.clone();
    let label_b = d.options[259].label.clone();
    let mut answers1 = Map::new();
    for qid in ["pick0", "pick1"] {
        answers1.insert(
            qid.to_string(),
            json!({
                "type": "choice",
                "choice": label_a,
                "probabilities": { label_a.clone(): 0.9, label_b.clone(): 0.8 },
            }),
        );
    }
    let resp1 = JevResponse {
        answers: answers1,
        input_tokens: 1100,
    };
    let resp2 = choice_resp("pick", &[(&label_a, 0.3), (&label_b, 0.7)], 350);

    let (rec, captured) = RecordingJev::new(FakeJev::new(vec![Ok(resp1), Ok(resp2)]));
    let tlog = TeacherLog::start(Vec::new(), 5);
    let mut pilot =
        JevPilot::new(rec, &db, PilotProfile::sharp(), 5).with_teacher_sink(tlog.sink());
    let _ = pilot.decide(&view_for(&d, &board)).unwrap();

    let end = jev_yugioh::duel::DuelResult {
        outcome: DuelOutcome::Draw,
        turns: 3,
        decisions: 1,
    };
    let bytes = tlog.finish(&end).unwrap();
    let lines = parse_jsonl(&bytes);
    let ex = &lines[0]["exchange"];
    assert_eq!(ex["plan"], "chunked");
    let calls = ex["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    let captured = captured.lock().unwrap();
    assert_eq!(calls[0]["request"], wire_body(&captured[0]));
    assert_eq!(calls[1]["request"], wire_body(&captured[1]));
    assert_eq!(calls[0]["input_tokens"], 1100);
    assert_eq!(calls[1]["input_tokens"], 350);
}

#[test]
fn many_plan_has_one_noul_per_option() {
    let (_dir, db) = make_db(&[
        (100, "Alpha", ""),
        (101, "Beta", ""),
        (102, "Gamma", ""),
        (103, "Delta", ""),
    ]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102, 103], false, 1, 2);

    let fake = FakeJev::new(vec![Ok(noul_resp(&[0.2, 0.9, 0.7, 0.1], 280))]);
    let tlog = TeacherLog::start(Vec::new(), 3);
    let mut pilot =
        JevPilot::new(fake, &db, PilotProfile::sharp(), 3).with_teacher_sink(tlog.sink());
    let _ = pilot.decide(&view_for(&d, &board)).unwrap();

    let end = jev_yugioh::duel::DuelResult {
        outcome: DuelOutcome::Draw,
        turns: 3,
        decisions: 1,
    };
    let bytes = tlog.finish(&end).unwrap();
    let lines = parse_jsonl(&bytes);
    let ex = &lines[0]["exchange"];
    assert_eq!(ex["plan"], "many");
    let calls = ex["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0]["request"]["questions"].as_object().unwrap().len(),
        4
    );
    assert_eq!(
        calls[0]["request"]["state"]["selection_options"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(ex["picks"], json!([1, 2]));
}

#[test]
fn many_shortlist_decision_has_two_calls() {
    let cards: Vec<(u32, String, String)> = (1..=48)
        .map(|i| (2000 + i, format!("GY Card {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=48).map(|i| 2000 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 2);

    let label_a = d.options[3].label.clone();
    let label_b = d.options[29].label.clone();
    let mut answers1 = Map::new();
    for qid in ["pick0", "pick1", "pick2"] {
        answers1.insert(
            qid.to_string(),
            json!({
                "type": "choice",
                "choice": label_a,
                "probabilities": { label_a.clone(): 0.6, label_b.clone(): 0.3 },
            }),
        );
    }
    let resp1 = JevResponse {
        answers: answers1,
        input_tokens: 1300,
    };
    let mut answers2 = Map::new();
    for i in 0..48usize {
        let p = match i {
            3 => 0.9,
            29 => 0.8,
            _ => 0.2,
        };
        answers2.insert(format!("o{i}"), json!({"type": "noul", "noul": p}));
    }
    let resp2 = JevResponse {
        answers: answers2,
        input_tokens: 900,
    };

    let (rec, captured) = RecordingJev::new(FakeJev::new(vec![Ok(resp1), Ok(resp2)]));
    let tlog = TeacherLog::start(Vec::new(), 11);
    let mut pilot =
        JevPilot::new(rec, &db, PilotProfile::sharp(), 11).with_teacher_sink(tlog.sink());
    let _ = pilot.decide(&view_for(&d, &board)).unwrap();

    let end = jev_yugioh::duel::DuelResult {
        outcome: DuelOutcome::Draw,
        turns: 3,
        decisions: 1,
    };
    let bytes = tlog.finish(&end).unwrap();
    let lines = parse_jsonl(&bytes);
    let ex = &lines[0]["exchange"];
    assert_eq!(ex["plan"], "many_shortlist");
    let calls = ex["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    let captured = captured.lock().unwrap();
    assert_eq!(calls[0]["request"], wire_body(&captured[0]));
    assert_eq!(calls[1]["request"], wire_body(&captured[1]));
    assert_eq!(
        calls[0]["request"]["questions"].as_object().unwrap().len(),
        3
    );
    assert_eq!(
        calls[1]["request"]["questions"].as_object().unwrap().len(),
        20
    );
    assert_eq!(ex["picks"], json!([3, 29]));
}

#[test]
fn skip_and_forced_write_no_line() {
    let (_dir, db) = make_db(&[(100, "Alpha", "")]);
    let tlog = TeacherLog::start(Vec::new(), 2);
    let mut p0 = JevPilot::new(FakeJev::new(vec![]), &db, PilotProfile::sharp(), 2)
        .with_teacher_sink(tlog.sink());
    let mut p1 = GreedyPilot::new(&db);

    let engine = ScriptedEngine::from_batches(vec![
        // Forced 1-option chain pass for player 0 (never calls Pilot::decide).
        vec![pass_only_chain(0)],
        // Plan::Skip (RockPaperScissors) calls Pilot::decide but makes 0 Jev calls.
        vec![RawMessage {
            kind: sys::MSG_ROCK_PAPER_SCISSORS as u8,
            body: vec![0],
        }],
        vec![RawMessage {
            kind: sys::MSG_WIN as u8,
            body: vec![0, 1],
        }],
    ]);
    let start = DuelStart {
        seed: 2,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["jev".into(), "greedy".into()],
    };
    let record = DuelRecord::start(Vec::new(), None, &start).unwrap();
    let (result, _duel_buf) =
        play_duel_with_engine(Ok(engine), &db, vec![], [&mut p0, &mut p1], record).unwrap();
    let teacher_bytes = tlog.finish(&result).unwrap();

    let lines = parse_jsonl(&teacher_bytes);
    assert_eq!(lines.len(), 1, "expected only duel_end, got {lines:?}");
    assert_eq!(lines[0]["duel_end"], json!(result));
}

#[test]
fn effect_and_picks_match_duel_record_line() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let card_state = |id| CardState {
        id: CardId(id),
        position: sys::POS_FACEUP,
        attack: 1000,
        defense: 1000,
        materials: 0,
        public: true,
    };
    let mut board = Board::default();
    board.players[0].grave = vec![Some(card_state(100))];
    board.players[0].deck = vec![Some(card_state(101))];

    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 1);
    let resp = choice_resp(
        "pick",
        &[
            (&d.options[0].label, 0.50),
            (&d.options[1].label, 0.30),
            (&d.options[2].label, 0.20),
        ],
        150,
    );

    // Run three separate Duels forcing each profile effect: temperature, memory, and error.
    let profiles = [
        PilotProfile {
            name: "warm".into(),
            temperature: 2.0,
            memory: 0.0,
            error_rate: 0.0,
        },
        PilotProfile {
            name: "forgetful".into(),
            temperature: 0.0,
            memory: 1.0,
            error_rate: 0.0,
        },
        PilotProfile {
            name: "clumsy".into(),
            temperature: 0.0,
            memory: 0.0,
            error_rate: 1.0,
        },
    ];

    let mut saw_effects = Vec::new();
    for profile in profiles {
        let batches: Vec<Vec<RawMessage>> = (0..10)
            .map(|_| vec![select_card_msg(&[100, 101, 102], false, 1, 1)])
            .chain(std::iter::once(vec![RawMessage {
                kind: sys::MSG_WIN as u8,
                body: vec![0, 1],
            }]))
            .collect();
        let engine = ScriptedEngine::from_batches(batches).with_board(board.clone());
        let tlog = TeacherLog::start(Vec::new(), 7);
        let mut p0 = JevPilot::new(FakeJev::new(vec![Ok(resp.clone())]), &db, profile, 7)
            .with_teacher_sink(tlog.sink());
        let mut p1 = GreedyPilot::new(&db);
        let start = DuelStart {
            seed: 7,
            deck_sizes: [(40, 0), (40, 0)],
            pilots: ["jev".into(), "greedy".into()],
        };
        let record = DuelRecord::start(Vec::new(), None, &start).unwrap();
        let (result, duel_buf) =
            play_duel_with_engine(Ok(engine), &db, vec![], [&mut p0, &mut p1], record).unwrap();
        let teacher_buf = tlog.finish(&result).unwrap();

        let duel_lines: Vec<Value> = parse_jsonl(&duel_buf)
            .into_iter()
            .filter(|v| v.get("pilot").is_some())
            .collect();
        let teacher_exchanges: Vec<Value> = parse_jsonl(&teacher_buf)
            .into_iter()
            .filter_map(|v| v.get("exchange").cloned())
            .collect();

        assert_eq!(duel_lines.len(), 10);
        assert_eq!(teacher_exchanges.len(), 10);
        for (dl, ex) in duel_lines.iter().zip(teacher_exchanges.iter()) {
            assert_eq!(ex["picks"], dl["picks"]);
            assert_eq!(ex["effect"], dl["note"]["effect"]);
            assert_eq!(ex["forgot"], dl["note"]["forgot"]);
            assert_eq!(ex["turn"], dl["turn"]);
            assert_eq!(ex["player"], dl["player"]);
            assert_eq!(ex["kind"], dl["kind"]);
            assert_eq!(ex["options"], dl["options"]);
            if let Some(eff) = ex["effect"].as_str() {
                saw_effects.push(eff.to_string());
            }
        }
    }
    for expected in ["temperature", "memory", "error"] {
        assert!(
            saw_effects.iter().any(|e| e == expected),
            "expected to observe '{expected}' effect in {saw_effects:?}"
        );
    }
}

#[test]
fn aborted_duel_still_ends_with_duel_end() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", "")]);
    let d = select_card_decision(&db, &[100, 101], false, 1, 1);
    let ok_resp = choice_resp(
        "pick",
        &[(&d.options[0].label, 0.8), (&d.options[1].label, 0.2)],
        120,
    );

    let fake = FakeJev::new(vec![Ok(ok_resp), Err("jev: HTTP 500: boom".into())]);
    let tlog = TeacherLog::start(Vec::new(), 12);
    let mut p0 = JevPilot::new(fake, &db, PilotProfile::sharp(), 12).with_teacher_sink(tlog.sink());
    let mut p1 = GreedyPilot::new(&db);

    let engine = ScriptedEngine::from_batches(vec![
        vec![select_card_msg(&[100, 101], false, 1, 1)],
        vec![select_card_msg(&[100, 101], false, 1, 1)],
    ]);
    let start = DuelStart {
        seed: 12,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["jev".into(), "greedy".into()],
    };
    let record = DuelRecord::start(Vec::new(), None, &start).unwrap();
    let (result, _duel_buf) =
        play_duel_with_engine(Ok(engine), &db, vec![], [&mut p0, &mut p1], record).unwrap();
    assert!(matches!(result.outcome, DuelOutcome::Aborted { .. }));

    // Call finish while `p0` STILL holds a live `TeacherSink` clone.
    let lingering_sink = tlog.sink();
    let teacher_bytes = tlog.finish(&result).unwrap();
    let lines = parse_jsonl(&teacher_bytes);
    assert_eq!(
        lines.len(),
        2,
        "expected 1 exchange + 1 duel_end: {lines:?}"
    );
    assert!(lines[0].get("exchange").is_some());
    assert_eq!(lines[1]["duel_end"], json!(result));

    // Any subsequent write through a lingering sink fails cleanly.
    let write_after_finish = lingering_sink.record(&jev_yugioh::pilot::TeacherExchange {
        player: 0,
        turn: 1,
        phase: "Main Phase 1",
        kind: jev_yugioh::engine::decision::DecisionKind::SelectCard,
        prompt: None,
        options: &[],
        order: &[],
        recall: jev_yugioh::jev::questions::Recall::FULL,
        forgot: &[],
        plan: "one",
        calls: &[],
        picks: &[],
        effect: None,
    });
    assert!(write_after_finish.is_err());
    let _ = p0;
}

#[test]
fn teacher_log_drop_writes_aborted_duel_end() {
    let shared = SharedBuf::new();
    {
        let tlog = TeacherLog::start(shared.clone(), 44);
        let _sink = tlog.sink();
        // Dropped without calling `finish`.
    }
    let bytes = shared.bytes();
    let lines = parse_jsonl(&bytes);
    assert_eq!(lines.len(), 1);
    let reason = lines[0]["duel_end"]["outcome"]["Aborted"]["reason"]
        .as_str()
        .expect("Aborted reason on drop");
    assert!(reason.contains("dropped"), "{reason}");
}

#[test]
fn jev_pilot_with_teacher_sink_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<JevPilot<'_, FakeJev>>();
    assert_send::<TeacherLog<Vec<u8>>>();
}

#[test]
fn teacher_log_path_strips_jsonl_suffix() {
    assert_eq!(
        teacher_log_path(Path::new("runs/a.jsonl"), 0),
        PathBuf::from("runs/a.teacher-p0.jsonl")
    );
    assert_eq!(
        teacher_log_path(Path::new("runs/a.b.jsonl"), 1),
        PathBuf::from("runs/a.b.teacher-p1.jsonl")
    );
    assert_eq!(
        teacher_log_path(Path::new("runs/a"), 0),
        PathBuf::from("runs/a.teacher-p0.jsonl")
    );
}

#[test]
fn flag_without_jev_side_is_error_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let lflist = data.join("lflist");
    let scripts = dir.path().join("scripts");
    std::fs::create_dir_all(&lflist).unwrap();
    std::fs::create_dir_all(&scripts).unwrap();

    let c = Connection::open(data.join("cards.cdb")).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);",
    )
    .unwrap();
    c.execute_batch("BEGIN").unwrap();
    for id in 100u32..=113 {
        c.execute(
            "INSERT INTO datas VALUES (?1, 3, 0, 0, 17, 1500, 1200, 4, 1, 1, 0)",
            [id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO texts VALUES (?1, ?2, '')",
            rusqlite::params![id, format!("Vanilla {id}")],
        )
        .unwrap();
    }
    c.execute_batch("COMMIT").unwrap();
    std::fs::write(lflist.join("0TCG.lflist.conf"), "!2026.01 TCG\n").unwrap();
    std::fs::write(scripts.join("constant.lua"), "").unwrap();

    let mut ydk = String::from("#main\n");
    for id in 100u32..=112 {
        for _ in 0..3 {
            ydk.push_str(&format!("{id}\n"));
        }
    }
    ydk.push_str("113\n#extra\n!side\n");
    let deck = dir.path().join("good.ydk");
    std::fs::write(&deck, ydk).unwrap();

    let log = dir.path().join("duel.jsonl");
    Command::cargo_bin("ygo")
        .unwrap()
        .current_dir(dir.path())
        .env_remove("YGO_FAKE_JEV")
        .args(["duel", "--first"])
        .arg(&deck)
        .arg("--second")
        .arg(&deck)
        .arg("--data")
        .arg(&data)
        .arg("--scripts")
        .arg(&scripts)
        .args(["--pilots", "greedy,greedy", "--teacher-log", "--log"])
        .arg(&log)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("--teacher-log"));

    assert!(!log.exists());
    assert!(!teacher_log_path(&log, 0).exists());
    assert!(!teacher_log_path(&log, 1).exists());
}

#[test]
#[ignore = "needs data/cards.cdb and vendor/CardScripts; run with -- --ignored"]
fn cli_teacher_log_writes_per_side_file_with_duel_end() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("run.jsonl");
    let fake_path = dir.path().join("fake_jev.jsonl");
    std::fs::write(
        &fake_path,
        "{\"answers\":{\"pick\":{\"type\":\"choice\",\"choice\":\"End turn\",\"probabilities\":{\"End turn\":1.0}}},\"input_tokens\":250}\n",
    )
    .unwrap();

    let deck = root().join("tests/fixtures/vanilla.ydk");
    Command::cargo_bin("ygo")
        .unwrap()
        .current_dir(root())
        .env_remove("TYPESAFE_API_KEY")
        .env("YGO_FAKE_JEV", &fake_path)
        .args(["duel", "--no-banlist", "--first"])
        .arg(&deck)
        .arg("--second")
        .arg(&deck)
        .args([
            "--seed",
            "1",
            "--pilots",
            "jev,greedy",
            "--profile",
            "sharp",
            "--cap",
            "0.50",
            "--teacher-log",
            "--log",
        ])
        .arg(&log)
        .assert()
        .success();

    let p0_teacher = teacher_log_path(&log, 0);
    let p1_teacher = teacher_log_path(&log, 1);
    assert!(p0_teacher.is_file(), "missing {}", p0_teacher.display());
    assert!(
        !p1_teacher.exists(),
        "greedy side must not write {}",
        p1_teacher.display()
    );

    let duel_text = std::fs::read_to_string(&log).unwrap();
    let duel_lines: Vec<Value> = duel_text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let teacher_text = std::fs::read_to_string(&p0_teacher).unwrap();
    let teacher_lines: Vec<Value> = teacher_text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();

    assert!(teacher_lines.len() >= 2, "expected exchanges + duel_end");
    for line in &teacher_lines[..teacher_lines.len() - 1] {
        let ex = &line["exchange"];
        assert_eq!(ex["seed"], 1);
        assert_eq!(ex["player"], 0);
        assert_eq!(ex["calls"][0]["request"]["model"], "jev-1.14.0");
    }
    assert_eq!(teacher_lines.last(), duel_lines.last());
    assert_eq!(
        teacher_lines
            .iter()
            .filter(|l| l.get("duel_end").is_some())
            .count(),
        1
    );
}
