//! The Duel loop. Offline tests drive `play_duel_with_engine` over
//! `ScriptedEngine`/`ThreadedEngine`; real-engine smoke tests need
//! `data/cards.cdb` and `vendor/CardScripts` (run with `-- --ignored`).

use jev_yugioh::data::cards::CardDb;
use jev_yugioh::data::deck::{Deck, ScriptDir};
use jev_yugioh::duel::{play_duel, play_duel_with_engine, DuelOutcome, DuelRecord, DuelStart};
use jev_yugioh::engine::{
    DuelSetup, EngineError, RawMessage, ScriptedEngine, ScriptedStep, ThreadedEngine,
};
use jev_yugioh::jev::{Budget, BudgetedJev, FakeJev, JevResponse, USD_PER_INPUT_TOKEN};
use jev_yugioh::pilot::{Choice, DecisionView, GreedyPilot, JevPilot, Pilot, PilotProfile};
use ocg_sys as sys;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn empty_db() -> (tempfile::TempDir, CardDb) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);",
    )
    .unwrap();
    let db = CardDb::open(&path).unwrap();
    (dir, db)
}

fn fixture(name: &str) -> RawMessage {
    let bytes = std::fs::read(root().join("tests/fixtures/decisions").join(name)).unwrap();
    RawMessage {
        kind: bytes[0],
        body: bytes[1..].to_vec(),
    }
}

fn sample_start() -> DuelStart {
    DuelStart {
        seed: 1,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["greedy".into(), "greedy".into()],
    }
}

fn parse_lines(buf: &[u8]) -> Vec<Value> {
    std::str::from_utf8(buf)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

struct BadPickPilot;

impl Pilot for BadPickPilot {
    fn name(&self) -> &str {
        "bad"
    }

    fn decide(&mut self, _view: &DecisionView) -> anyhow::Result<Choice> {
        Ok(Choice {
            picks: vec![999],
            confidence: None,
            note: None,
        })
    }
}

#[test]
fn startup_error_still_writes_duel_end() {
    let (_dir, db) = empty_db();
    let mut a = GreedyPilot::new(&db);
    let mut b = GreedyPilot::new(&db);
    let record = DuelRecord::start(Vec::new(), None, &sample_start()).unwrap();
    let engine: Result<ScriptedEngine, EngineError> =
        Err(EngineError::Other(anyhow::anyhow!("boom")));

    let (result, buf) =
        play_duel_with_engine(engine, &db, vec![], [&mut a, &mut b], record).unwrap();
    assert!(matches!(result.outcome, DuelOutcome::Aborted { .. }));
    assert_eq!(result.decisions, 0);

    let lines = parse_lines(&buf);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].get("duel_start").is_some());
    assert!(lines[1].get("duel_end").is_some());
}

#[test]
fn engine_error_and_parse_error_abort_with_duel_end() {
    let (_dir, db) = empty_db();
    // 1. Engine error mid-duel.
    {
        let mut a = GreedyPilot::new(&db);
        let mut b = GreedyPilot::new(&db);
        let record = DuelRecord::start(Vec::new(), None, &sample_start()).unwrap();
        let engine = ScriptedEngine::new(vec![ScriptedStep::err(anyhow::anyhow!("engine crash"))]);
        let (result, buf) =
            play_duel_with_engine(Ok(engine), &db, vec![], [&mut a, &mut b], record).unwrap();
        match &result.outcome {
            DuelOutcome::Aborted { reason } => assert!(reason.contains("engine crash"), "{reason}"),
            other => panic!("expected Aborted, got {other:?}"),
        }
        let lines = parse_lines(&buf);
        let ends = lines.iter().filter(|l| l.get("duel_end").is_some()).count();
        assert_eq!(ends, 1);
        assert!(lines.last().unwrap().get("duel_end").is_some());
    }

    // 2. Truncated decision message -> parse error.
    {
        let mut a = GreedyPilot::new(&db);
        let mut b = GreedyPilot::new(&db);
        let record = DuelRecord::start(Vec::new(), None, &sample_start()).unwrap();
        let truncated = RawMessage {
            kind: sys::MSG_SELECT_YESNO as u8,
            body: vec![0],
        };
        let engine = ScriptedEngine::from_batches(vec![vec![truncated]]);
        let (result, buf) =
            play_duel_with_engine(Ok(engine), &db, vec![], [&mut a, &mut b], record).unwrap();
        match &result.outcome {
            DuelOutcome::Aborted { reason } => assert!(reason.contains("parse"), "{reason}"),
            other => panic!("expected Aborted, got {other:?}"),
        }
        let lines = parse_lines(&buf);
        let ends = lines.iter().filter(|l| l.get("duel_end").is_some()).count();
        assert_eq!(ends, 1);
        assert!(lines.last().unwrap().get("duel_end").is_some());
    }
}

#[test]
fn invalid_encode_logs_decision_then_aborts() {
    let (_dir, db) = empty_db();
    let mut a = BadPickPilot;
    let mut b = BadPickPilot;
    let start = DuelStart {
        seed: 1,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["bad".into(), "bad".into()],
    };
    let record = DuelRecord::start(Vec::new(), None, &start).unwrap();
    let engine = ScriptedEngine::from_batches(vec![vec![fixture("select_yesno_34045.bin")]]);

    let (result, buf) =
        play_duel_with_engine(Ok(engine), &db, vec![], [&mut a, &mut b], record).unwrap();
    assert_eq!(result.decisions, 1);
    match &result.outcome {
        DuelOutcome::Aborted { reason } => assert!(reason.contains("invalid choice"), "{reason}"),
        other => panic!("expected Aborted, got {other:?}"),
    }

    let lines = parse_lines(&buf);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].get("duel_start").is_some());
    assert_eq!(lines[1]["picks"], serde_json::json!([999]));
    assert!(lines[2].get("duel_end").is_some());
}

#[test]
fn threaded_engine_timeout_aborts_with_one_duel_end() {
    let (_dir, db) = empty_db();
    let mut a = GreedyPilot::new(&db);
    let mut b = GreedyPilot::new(&db);
    let record = DuelRecord::start(Vec::new(), None, &sample_start()).unwrap();
    let engine = ThreadedEngine::spawn(Duration::from_millis(50), || {
        Ok(ScriptedEngine::new(vec![ScriptedStep::ok(vec![fixture(
            "select_yesno_34045.bin",
        )])
        .with_delay(Duration::from_millis(200))]))
    });

    let (result, buf) =
        play_duel_with_engine(engine, &db, vec![], [&mut a, &mut b], record).unwrap();
    assert_eq!(
        result.outcome,
        DuelOutcome::Aborted {
            reason: "engine timeout".into()
        }
    );
    let lines = parse_lines(&buf);
    let ends = lines.iter().filter(|l| l.get("duel_end").is_some()).count();
    assert_eq!(ends, 1);
    assert!(lines.last().unwrap().get("duel_end").is_some());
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

struct CountingPilot<'a> {
    inner: GreedyPilot<'a>,
    calls: usize,
}

impl Pilot for CountingPilot<'_> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn decide(&mut self, view: &DecisionView) -> anyhow::Result<Choice> {
        self.calls += 1;
        self.inner.decide(view)
    }
}

struct FailOnThirdPilot<'a> {
    inner: GreedyPilot<'a>,
    calls: usize,
}

impl Pilot for FailOnThirdPilot<'_> {
    fn name(&self) -> &str {
        "flaky"
    }

    fn decide(&mut self, view: &DecisionView) -> anyhow::Result<Choice> {
        self.calls += 1;
        if self.calls == 3 {
            anyhow::bail!("jev unreachable");
        }
        self.inner.decide(view)
    }
}

#[test]
fn forced_decisions_skip_the_pilot() {
    let (_dir, db) = empty_db();
    let mut a = CountingPilot {
        inner: GreedyPilot::new(&db),
        calls: 0,
    };
    let mut b = CountingPilot {
        inner: GreedyPilot::new(&db),
        calls: 0,
    };
    let record = DuelRecord::start(Vec::new(), None, &sample_start()).unwrap();
    let engine = ScriptedEngine::from_batches(vec![
        vec![pass_only_chain(0)],
        vec![fixture("select_idlecmd_25036.bin")],
        vec![pass_only_chain(1)],
        vec![fixture("select_yesno_34045.bin")],
        vec![RawMessage {
            kind: sys::MSG_WIN as u8,
            body: vec![0, 1],
        }],
    ]);

    let (result, buf) =
        play_duel_with_engine(Ok(engine), &db, vec![], [&mut a, &mut b], record).unwrap();
    assert_eq!(
        result.outcome,
        DuelOutcome::Win {
            winner: 0,
            reason: 1
        }
    );

    let lines = parse_lines(&buf);
    let decision_lines: Vec<&Value> = lines.iter().filter(|l| l.get("pilot").is_some()).collect();
    let forced_count = decision_lines
        .iter()
        .filter(|l| l.get("forced") == Some(&Value::Bool(true)))
        .count();
    let unforced_count = decision_lines
        .iter()
        .filter(|l| l.get("forced").is_none())
        .count();

    assert_eq!(forced_count, 2);
    assert_eq!(unforced_count, 2);
    assert_eq!(a.calls + b.calls, unforced_count);
    assert_eq!(result.decisions as usize, decision_lines.len());
}

#[test]
fn pilot_error_aborts_with_duel_end() {
    let (_dir, db) = empty_db();
    let mut a = FailOnThirdPilot {
        inner: GreedyPilot::new(&db),
        calls: 0,
    };
    let mut b = FailOnThirdPilot {
        inner: GreedyPilot::new(&db),
        calls: 0,
    };
    let start = DuelStart {
        seed: 1,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["flaky".into(), "flaky".into()],
    };
    let record = DuelRecord::start(Vec::new(), None, &start).unwrap();
    // select_idlecmd_25036.bin asks player 1 every time, so player 1's Pilot hits call 3.
    let engine = ScriptedEngine::from_batches(vec![
        vec![fixture("select_idlecmd_25036.bin")],
        vec![fixture("select_idlecmd_25036.bin")],
        vec![fixture("select_idlecmd_25036.bin")],
    ]);

    let (result, buf) =
        play_duel_with_engine(Ok(engine), &db, vec![], [&mut a, &mut b], record).unwrap();
    match &result.outcome {
        DuelOutcome::Aborted { reason } => {
            assert!(reason.starts_with("pilot "), "{reason}");
            assert!(reason.contains("jev unreachable"), "{reason}");
        }
        other => panic!("expected Aborted, got {other:?}"),
    }
    assert_eq!(result.decisions, 2);

    let lines = parse_lines(&buf);
    let decision_lines = lines.iter().filter(|l| l.get("pilot").is_some()).count();
    let ends = lines.iter().filter(|l| l.get("duel_end").is_some()).count();
    assert_eq!(decision_lines, 2);
    assert_eq!(ends, 1);
    assert!(lines.last().unwrap().get("duel_end").is_some());
}

#[test]
fn jev_spend_cap_aborts_mid_duel_with_duel_end() {
    let (_dir, db) = empty_db();
    let mut answers = Map::new();
    answers.insert(
        "pick".into(),
        json!({
            "type": "choice",
            "choice": "End turn",
            "probabilities": {"End turn": 1.0},
        }),
    );
    let resp = JevResponse {
        answers,
        input_tokens: 1_000_000,
    };
    let cap = 1_000_000.0 * USD_PER_INPUT_TOKEN;
    let budget = Arc::new(Mutex::new(Budget::new(cap)));
    let fake = FakeJev::new(vec![Ok(resp.clone()), Ok(resp)]);
    let budgeted = BudgetedJev::new(fake, Arc::clone(&budget));

    let mut a = GreedyPilot::new(&db);
    let mut b = JevPilot::new(budgeted, &db, PilotProfile::sharp(), 1);
    let start = DuelStart {
        seed: 1,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["greedy".into(), "jev".into()],
    };
    let record = DuelRecord::start(Vec::new(), None, &start).unwrap();
    // select_idlecmd_25036.bin asks player 1 (the JevPilot) twice.
    let engine = ScriptedEngine::from_batches(vec![
        vec![fixture("select_idlecmd_25036.bin")],
        vec![fixture("select_idlecmd_25036.bin")],
    ]);

    let (result, buf) =
        play_duel_with_engine(Ok(engine), &db, vec![], [&mut a, &mut b], record).unwrap();
    match &result.outcome {
        DuelOutcome::Aborted { reason } => {
            assert!(reason.contains("spend cap"), "unexpected reason: {reason}");
        }
        other => panic!("expected Aborted, got {other:?}"),
    }
    assert_eq!(
        b.api().inner().requests().len(),
        1,
        "second Jev call must never be sent"
    );
    assert!(budget.lock().unwrap().spent_usd() <= cap);
    assert_eq!(result.decisions, 1);

    let lines = parse_lines(&buf);
    let decision_lines: Vec<&Value> = lines.iter().filter(|l| l.get("pilot").is_some()).collect();
    assert_eq!(decision_lines.len(), 1);
    assert_eq!(decision_lines[0]["note"]["profile"], "sharp");
    assert_eq!(decision_lines[0]["note"]["calls"], 1);
    assert_eq!(decision_lines[0]["note"]["tokens"], 1_000_000);

    let ends = lines.iter().filter(|l| l.get("duel_end").is_some()).count();
    assert_eq!(ends, 1);
    assert!(lines.last().unwrap().get("duel_end").is_some());
}

fn run(seed: u64) -> (jev_yugioh::duel::DuelResult, Vec<u8>) {
    let db = CardDb::open(&root().join("data/cards.cdb")).unwrap();
    let scripts = ScriptDir::new(root().join("vendor/CardScripts"));
    let text = std::fs::read_to_string(root().join("tests/fixtures/vanilla.ydk")).unwrap();
    let deck = Deck::from_ydk(&text).unwrap();
    let mut a = GreedyPilot::new(&db);
    let mut b = GreedyPilot::new(&db);
    let mut log = Vec::new();
    let result = play_duel(
        DuelSetup {
            db: &db,
            scripts: &scripts,
            decks: [&deck, &deck],
            seed,
        },
        [&mut a, &mut b],
        &mut log,
    )
    .unwrap();
    (result, log)
}

#[test]
#[ignore = "needs data/cards.cdb and vendor/CardScripts; run with cargo test --release -- --ignored"]
fn vanilla_mirror_finishes() {
    let (result, log) = run(1);
    eprintln!("{result:?}");
    assert!(
        matches!(result.outcome, DuelOutcome::Win { .. } | DuelOutcome::Draw),
        "{result:?}"
    );
    assert!(result.decisions < 5000, "{result:?}");
    let text = String::from_utf8(log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.first().unwrap().contains("\"duel_start\""));
    assert!(lines.last().unwrap().contains("\"duel_end\""));
    assert_eq!(lines.len() as u32, result.decisions + 2);
    for l in &lines {
        serde_json::from_str::<serde_json::Value>(l).unwrap();
    }
}

#[test]
#[ignore = "needs data/cards.cdb and vendor/CardScripts; run with cargo test --release -- --ignored"]
fn same_seed_same_log() {
    let (r1, l1) = run(1);
    let (r2, l2) = run(1);
    assert_eq!(r1, r2);
    assert_eq!(l1, l2);
}
