use jev_yugioh::data::cards::CardDb;
use jev_yugioh::duel::{DecisionLog, DuelOutcome, DuelRecord, DuelStart, RunMeta};
use jev_yugioh::engine::decision::Decision;
use jev_yugioh::engine::RawMessage;
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;

fn sample_decision() -> Decision {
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
    let bytes = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/decisions/select_yesno_34045.bin"),
    )
    .unwrap();
    let msg = RawMessage {
        kind: bytes[0],
        body: bytes[1..].to_vec(),
    };
    Decision::parse(&msg, &db, &[]).unwrap().unwrap()
}

#[test]
fn writes_run_start_decisions_and_single_end() {
    let decision = sample_decision();
    let run = RunMeta {
        first: PathBuf::from("a.ydk"),
        second: PathBuf::from("b.ydk"),
        seed: 7,
        pilots: ["greedy".into(), "greedy".into()],
        profile: None,
        model: None,
        cap_usd: None,
    };
    let start = DuelStart {
        seed: 7,
        deck_sizes: [(40, 15), (42, 0)],
        pilots: ["greedy".into(), "greedy".into()],
    };

    let mut record = DuelRecord::start(Vec::new(), Some(&run), &start).unwrap();
    record.note_turn(1);
    let note = serde_json::json!({"profile": "sharp", "effect": null, "calls": 1});
    record
        .log_decision(&DecisionLog {
            turn: 2,
            player: decision.player,
            pilot: "greedy",
            decision: &decision,
            picks: &[0],
            confidence: Some(0.75),
            forced: false,
            prompt: Some("Select the card(s) to Tribute"),
            note: Some(&note),
        })
        .unwrap();
    record
        .log_decision(&DecisionLog {
            turn: 2,
            player: decision.player,
            pilot: "greedy",
            decision: &decision,
            picks: &[1],
            confidence: None,
            forced: false,
            prompt: None,
            note: None,
        })
        .unwrap();
    assert_eq!(record.decisions(), 2);

    let (result, buf) = record
        .finish(
            DuelOutcome::Win {
                winner: 0,
                reason: 1,
            },
            3,
        )
        .unwrap();
    assert_eq!(result.turns, 3);
    assert_eq!(result.decisions, 2);

    let text = String::from_utf8(buf).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 5);

    assert_eq!(lines[0]["run"]["first"], "a.ydk");
    assert_eq!(lines[0]["run"]["second"], "b.ydk");
    assert_eq!(lines[0]["run"]["seed"], 7);
    assert_eq!(
        lines[0]["run"]["pilots"],
        serde_json::json!(["greedy", "greedy"])
    );
    assert!(lines[0]["run"].get("profile").is_none());
    assert!(lines[0]["run"].get("model").is_none());
    assert!(lines[0]["run"].get("cap_usd").is_none());

    assert_eq!(lines[1]["duel_start"]["seed"], 7);
    assert_eq!(
        lines[1]["duel_start"]["decks"],
        serde_json::json!([{"main": 40, "extra": 15}, {"main": 42, "extra": 0}])
    );
    assert_eq!(
        lines[1]["duel_start"]["pilots"],
        serde_json::json!(["greedy", "greedy"])
    );

    assert_eq!(lines[2]["turn"], 2);
    assert_eq!(lines[2]["player"], decision.player);
    assert_eq!(lines[2]["pilot"], "greedy");
    assert_eq!(lines[2]["kind"], "YesNo");
    assert_eq!(lines[2]["picks"], serde_json::json!([0]));
    assert_eq!(lines[2]["confidence"], 0.75);
    assert_eq!(lines[2]["prompt"], "Select the card(s) to Tribute");
    assert_eq!(lines[2]["note"], note);
    assert!(lines[2].get("forced").is_none());
    assert!(lines[2]["options"].is_array());

    assert_eq!(lines[3]["prompt"], Value::Null);
    assert!(lines[3].get("note").is_none());

    assert_eq!(lines[4]["duel_end"]["turns"], 3);
    assert_eq!(lines[4]["duel_end"]["decisions"], 2);
    assert_eq!(lines[4]["duel_end"]["outcome"]["Win"]["winner"], 0);
    assert_eq!(lines[4]["duel_end"]["outcome"]["Win"]["reason"], 1);
}

#[test]
fn drop_without_finish_writes_fallback_duel_end() {
    let mut buf = Vec::new();
    let start = DuelStart {
        seed: 1,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["greedy".into(), "greedy".into()],
    };
    {
        let mut record = DuelRecord::start(&mut buf, None, &start).unwrap();
        record.note_turn(4);
    }
    let text = String::from_utf8(buf).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].get("duel_start").is_some());
    assert!(lines[1]["duel_end"]["outcome"].get("Aborted").is_some());
    assert_eq!(lines[1]["duel_end"]["turns"], 4);
    assert_eq!(lines[1]["duel_end"]["decisions"], 0);
}

#[test]
fn writes_jev_run_meta_fields_when_present() {
    let run = RunMeta {
        first: PathBuf::from("a.ydk"),
        second: PathBuf::from("b.ydk"),
        seed: 9,
        pilots: ["jev".into(), "greedy".into()],
        profile: Some("casual".into()),
        model: Some("jev-1.14.0".into()),
        cap_usd: Some(0.10),
    };
    let start = DuelStart {
        seed: 9,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["jev".into(), "greedy".into()],
    };
    let record = DuelRecord::start(Vec::new(), Some(&run), &start).unwrap();
    let (_, buf) = record.finish(DuelOutcome::Draw, 1).unwrap();
    let first: Value =
        serde_json::from_str(std::str::from_utf8(&buf).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(first["run"]["pilots"], serde_json::json!(["jev", "greedy"]));
    assert_eq!(first["run"]["profile"], "casual");
    assert_eq!(first["run"]["model"], "jev-1.14.0");
    assert_eq!(first["run"]["cap_usd"], 0.10);
}
