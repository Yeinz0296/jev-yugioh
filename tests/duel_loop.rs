//! The Duel loop. Offline tests drive `play_duel_with_engine` over
//! `ScriptedEngine`/`ThreadedEngine`; real-engine smoke tests need
//! `data/cards.cdb` and `vendor/CardScripts` (run with `-- --ignored`).

use jev_yugioh::data::cards::CardDb;
use jev_yugioh::data::deck::{Deck, ScriptDir};
use jev_yugioh::duel::{play_duel, play_duel_with_engine, DuelOutcome, DuelRecord, DuelStart};
use jev_yugioh::engine::{
    DuelSetup, EngineError, RawMessage, ScriptedEngine, ScriptedStep, ThreadedEngine,
};
use jev_yugioh::pilot::{Choice, DecisionView, GreedyPilot, Pilot};
use ocg_sys as sys;
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;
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
