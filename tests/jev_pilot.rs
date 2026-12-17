use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::duel::{play_duel_with_engine, DuelOutcome, DuelRecord, DuelStart};
use jev_yugioh::engine::board::{Board, CardState};
use jev_yugioh::engine::decision::Decision;
use jev_yugioh::engine::{RawMessage, ScriptedEngine};
use jev_yugioh::jev::{Budget, BudgetedJev, FakeJev, JevResponse};
use jev_yugioh::pilot::{DecisionView, GreedyPilot, JevPilot, Pilot, PilotProfile};
use ocg_sys as sys;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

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

fn select_sum_exact_decision(
    db: &CardDb,
    acc: u32,
    min: u32,
    max: u32,
    params: &[u32],
) -> Decision {
    let mut body = vec![0u8, 0u8 /* exact */];
    body.extend_from_slice(&acc.to_le_bytes());
    body.extend_from_slice(&min.to_le_bytes());
    body.extend_from_slice(&max.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes()); // must_count = 0
    body.extend_from_slice(&(params.len() as u32).to_le_bytes());
    for (i, &p) in params.iter().enumerate() {
        let code = 100 + i as u32;
        body.extend_from_slice(&code.to_le_bytes());
        body.push(0);
        body.push(sys::LOCATION_MZONE as u8);
        body.extend_from_slice(&(i as u32).to_le_bytes());
        body.extend_from_slice(&sys::POS_FACEUP_ATTACK.to_le_bytes());
        body.extend_from_slice(&p.to_le_bytes());
    }
    Decision::parse(
        &RawMessage {
            kind: sys::MSG_SELECT_SUM as u8,
            body,
        },
        db,
        &[],
    )
    .unwrap()
    .unwrap()
}

fn view_for<'a>(decision: &'a Decision, board: &'a Board) -> DecisionView<'a> {
    DecisionView {
        decision,
        turn: 1,
        phase: 0x04,
        life_points: [8000, 8000],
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

#[test]
fn profile_lookup_by_name() {
    let sharp = PilotProfile::by_name("sharp").unwrap();
    assert_eq!(sharp, PilotProfile::sharp());
    assert_eq!(sharp.temperature, 0.0);
    assert_eq!(sharp.memory, 0.0);
    assert_eq!(sharp.error_rate, 0.0);

    let casual = PilotProfile::by_name("casual").unwrap();
    assert_eq!(casual, PilotProfile::casual());
    assert_eq!(casual.temperature, 1.0);
    assert_eq!(casual.memory, 0.3);
    assert_eq!(casual.error_rate, 0.03);

    assert!(PilotProfile::by_name("unknown").is_err());
}

#[test]
fn sharp_takes_jev_argmax() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 1);

    let fake = FakeJev::new(vec![Ok(choice_resp(
        "pick",
        &[
            (&d.options[0].label, 0.2),
            (&d.options[1].label, 0.7),
            (&d.options[2].label, 0.1),
        ],
        250,
    ))]);
    let mut pilot = JevPilot::new(fake, &db, PilotProfile::sharp(), 42);
    assert_eq!(pilot.name(), "jev");

    let choice = pilot.decide(&view_for(&d, &board)).unwrap();
    assert_eq!(choice.picks, vec![1]);
    assert!((choice.confidence.unwrap() - 0.7).abs() < 1e-6);

    let note = choice.note.expect("JevPilot sets note");
    assert_eq!(note["profile"], "sharp");
    assert_eq!(note["jev_top"], d.options[1].label);
    assert_eq!(note["effect"], Value::Null);
    assert_eq!(note["forgot"], json!([]));
    assert_eq!(note["tokens"], 250);
    assert_eq!(note["calls"], 1);
    assert_eq!(note["fallback"], false);
    assert_eq!(note["skipped"], false);
}

#[test]
fn shuffle_maps_back_to_the_right_option() {
    let (_dir, db) = make_db(&[
        (100, "Alpha", ""),
        (101, "Beta", ""),
        (102, "Gamma", ""),
        (103, "Delta", ""),
    ]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102, 103], false, 1, 1);
    let target = 2usize;

    let mut saw_different_order = false;
    let mut first_order: Option<Vec<String>> = None;
    for seed in 0..20u64 {
        let fake = FakeJev::new(vec![Ok(choice_resp(
            "pick",
            &[
                (&d.options[0].label, 0.05),
                (&d.options[1].label, 0.10),
                (&d.options[2].label, 0.80),
                (&d.options[3].label, 0.05),
            ],
            100,
        ))]);
        let mut pilot = JevPilot::new(fake, &db, PilotProfile::sharp(), seed);
        let choice = pilot.decide(&view_for(&d, &board)).unwrap();
        assert_eq!(choice.picks, vec![target], "seed {seed}");

        let keys: Vec<String> = pilot.api().requests()[0].questions["pick"]["criteria"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        match &first_order {
            None => first_order = Some(keys),
            Some(first) if first != &keys => saw_different_order = true,
            _ => {}
        }
    }
    assert!(
        saw_different_order,
        "expected seeds to shuffle option order"
    );
}

#[test]
fn temperature_sometimes_picks_lower_option() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 1);
    let profile = PilotProfile {
        name: "warm".into(),
        temperature: 2.0,
        memory: 0.0,
        error_rate: 0.0,
    };

    let mut differed = 0usize;
    for seed in 0..200u64 {
        let fake = FakeJev::new(vec![Ok(choice_resp(
            "pick",
            &[
                (&d.options[0].label, 0.7),
                (&d.options[1].label, 0.2),
                (&d.options[2].label, 0.1),
            ],
            100,
        ))]);
        let mut pilot = JevPilot::new(fake, &db, profile.clone(), seed);
        let choice = pilot.decide(&view_for(&d, &board)).unwrap();
        assert_eq!(choice.picks.len(), 1);
        assert!(choice.picks[0] < d.options.len());
        assert!(d.encode(&choice.picks).is_ok());

        let note = choice.note.unwrap();
        if choice.picks != vec![0] {
            differed += 1;
            assert_eq!(note["effect"], "temperature");
        } else {
            assert_eq!(note["effect"], Value::Null);
        }
    }
    assert!(
        differed > 0,
        "expected T=2.0 to pick a non-argmax option at least once in 200 seeds"
    );
}

#[test]
fn error_rate_one_always_marks_error() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102], true, 0, 1);
    let profile = PilotProfile {
        name: "clumsy".into(),
        temperature: 0.0,
        memory: 0.0,
        error_rate: 1.0,
    };

    let mut saw_empty = false;
    let mut saw_non_empty = false;
    for seed in 0..40u64 {
        let fake = FakeJev::new(vec![Ok(choice_resp(
            "pick",
            &[
                (&d.options[0].label, 0.9),
                (&d.options[1].label, 0.05),
                (&d.options[2].label, 0.05),
            ],
            100,
        ))]);
        let mut pilot = JevPilot::new(fake, &db, profile.clone(), seed);
        let choice = pilot.decide(&view_for(&d, &board)).unwrap();
        assert!(d.encode(&choice.picks).is_ok());
        let note = choice.note.unwrap();
        assert_eq!(note["effect"], "error");
        if choice.picks.is_empty() {
            saw_empty = true;
        } else {
            saw_non_empty = true;
        }
    }
    assert!(
        saw_empty,
        "natural error on min=0 should sometimes pick Do nothing"
    );
    assert!(
        saw_non_empty,
        "natural error should sometimes pick an option"
    );
}

#[test]
fn memory_one_forgets_every_section() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", "")]);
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
    board.players[1].grave = vec![Some(card_state(101))];
    board.players[0].banished = vec![Some(card_state(100))];
    board.players[0].deck = vec![Some(card_state(101))];

    let d = select_card_decision(&db, &[100, 101], false, 1, 1);
    let profile = PilotProfile {
        name: "forgetful".into(),
        temperature: 0.0,
        memory: 1.0,
        error_rate: 0.0,
    };
    let fake = FakeJev::new(vec![Ok(choice_resp(
        "pick",
        &[(&d.options[0].label, 0.8), (&d.options[1].label, 0.2)],
        100,
    ))]);
    let mut pilot = JevPilot::new(fake, &db, profile, 7);
    let choice = pilot.decide(&view_for(&d, &board)).unwrap();

    let sent_state = &pilot.api().requests()[0].state;
    assert!(sent_state.get("your_graveyard").is_none());
    assert!(sent_state.get("opponent_graveyard").is_none());
    assert!(sent_state.get("banished").is_none());
    assert!(sent_state.get("your_deck").is_none());

    let note = choice.note.unwrap();
    assert_eq!(note["effect"], "memory");
    assert_eq!(note["forgot"], json!(["graves", "banished", "my_deck"]));
}

#[test]
fn many_falls_back_to_greedy_when_nothing_encodes() {
    let (_dir, db) = make_db(&[
        (100, "Level Four A", ""),
        (101, "Level Four B", ""),
        (102, "Level Three C", ""),
    ]);
    let board = Board::default();
    // Target exact sum = 8 with 1..=2 cards; options have values [4, 4, 3].
    // Only [0, 1] encodes (4 + 4 = 8).
    let d = select_sum_exact_decision(&db, 8, 1, 2, &[4, 4, 3]);
    // Jev ranks option 2 (value 3) highest and option 0 (value 4) second, so
    // prefixes [2] (sum 3) and [2, 0] (sum 7) both fail to encode -> greedy fallback.
    let fake = FakeJev::new(vec![Ok(noul_resp(&[0.6, 0.1, 0.9], 180))]);
    let mut pilot = JevPilot::new(fake, &db, PilotProfile::sharp(), 1);
    let choice = pilot.decide(&view_for(&d, &board)).unwrap();

    assert!(d.encode(&choice.picks).is_ok());
    assert_eq!(choice.picks, vec![0, 1]);
    let note = choice.note.unwrap();
    assert_eq!(note["fallback"], true);
    assert_eq!(note["calls"], 1);
    assert_eq!(note["tokens"], 180);
}

#[test]
fn chunked_makes_two_calls() {
    let cards: Vec<(u32, String, String)> = (1..=300)
        .map(|i| (1000 + i, format!("Card {i:03}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=300).map(|i| 1000 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 1);

    // Give Card 001 (index 0) 0.9 in whichever chunk it lands in, and Card 300 (index 299) 0.8
    // in whichever chunk it lands in; put both in both pick0 and pick1 answers so whichever
    // chunk holds each one picks it, then Call 2 picks Card 300.
    let label_a = d.options[0].label.clone();
    let label_b = d.options[299].label.clone();
    let mut answers1 = Map::new();
    for qid in ["pick0", "pick1"] {
        answers1.insert(
            qid.to_string(),
            json!({
                "type": "choice",
                "choice": label_a,
                "probabilities": {
                    label_a.clone(): 0.9,
                    label_b.clone(): 0.8,
                },
            }),
        );
    }
    let resp1 = JevResponse {
        answers: answers1,
        input_tokens: 1200,
    };
    let resp2 = choice_resp("pick", &[(&label_a, 0.3), (&label_b, 0.7)], 400);

    let fake = FakeJev::new(vec![Ok(resp1), Ok(resp2)]);
    let mut pilot = JevPilot::new(fake, &db, PilotProfile::sharp(), 5);
    let choice = pilot.decide(&view_for(&d, &board)).unwrap();

    assert_eq!(pilot.api().requests().len(), 2);
    assert!(d.encode(&choice.picks).is_ok());
    let note = choice.note.unwrap();
    assert_eq!(note["calls"], 2);
    assert_eq!(note["tokens"], 1600);
    assert_eq!(note["skipped"], false);
}

#[test]
fn spend_cap_error_propagates() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101], false, 1, 1);

    let fake = FakeJev::new(vec![Ok(choice_resp(
        "pick",
        &[(&d.options[0].label, 0.6), (&d.options[1].label, 0.4)],
        100,
    ))]);
    let budget = Arc::new(Mutex::new(Budget::new(1e-12)));
    let budgeted = BudgetedJev::new(fake, budget);
    let mut pilot = JevPilot::new(budgeted, &db, PilotProfile::sharp(), 1);

    let err = pilot.decide(&view_for(&d, &board)).unwrap_err();
    assert!(
        err.to_string().contains("spend cap"),
        "unexpected error: {err:#}"
    );
    assert_eq!(pilot.api().inner().requests().len(), 0);
}

#[test]
fn deterministic_for_same_seed_and_top_five_probs() {
    let (_dir, db) = make_db(&[
        (100, "Card A", ""),
        (101, "Card B", ""),
        (102, "Card C", ""),
        (103, "Card D", ""),
        (104, "Card E", ""),
        (105, "Card F", ""),
        (106, "Card G", ""),
    ]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102, 103, 104, 105, 106], false, 1, 1);
    let resp = choice_resp(
        "pick",
        &[
            (&d.options[0].label, 0.05),
            (&d.options[1].label, 0.30),
            (&d.options[2].label, 0.25),
            (&d.options[3].label, 0.15),
            (&d.options[4].label, 0.10),
            (&d.options[5].label, 0.08),
            (&d.options[6].label, 0.07),
        ],
        300,
    );

    let mut p1 = JevPilot::new(
        FakeJev::new(vec![Ok(resp.clone())]),
        &db,
        PilotProfile::casual(),
        99,
    );
    let mut p2 = JevPilot::new(
        FakeJev::new(vec![Ok(resp)]),
        &db,
        PilotProfile::casual(),
        99,
    );

    let c1 = p1.decide(&view_for(&d, &board)).unwrap();
    let c2 = p2.decide(&view_for(&d, &board)).unwrap();
    assert_eq!(c1, c2);

    let probs = c1.note.unwrap()["probs"].as_object().unwrap().clone();
    assert_eq!(probs.len(), 5, "probs must include top 5 only: {probs:?}");
    assert!(probs.contains_key(&d.options[1].label));
    assert!(!probs.contains_key(&d.options[0].label));
}

#[test]
fn optional_do_nothing_and_skip_handled() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", "")]);
    let board = Board::default();

    // 1. Optional single-pick where Jev prefers "Do nothing".
    let d_opt = select_card_decision(&db, &[100, 101], true, 0, 1);
    let fake = FakeJev::new(vec![Ok(choice_resp(
        "pick",
        &[
            (&d_opt.options[0].label, 0.1),
            (&d_opt.options[1].label, 0.1),
            ("Do nothing", 0.8),
        ],
        90,
    ))]);
    let mut pilot = JevPilot::new(fake, &db, PilotProfile::sharp(), 3);
    let choice = pilot.decide(&view_for(&d_opt, &board)).unwrap();
    assert!(choice.picks.is_empty());
    assert!(d_opt.encode(&choice.picks).is_ok());
    assert!((choice.confidence.unwrap() - 0.8).abs() < 1e-6);
    assert_eq!(choice.note.unwrap()["jev_top"], "Do nothing");

    // 2. Plan::Skip (RockPaperScissors) skips Jev with 0 calls and greedy pick.
    let rps = Decision::parse(
        &RawMessage {
            kind: sys::MSG_ROCK_PAPER_SCISSORS as u8,
            body: vec![0],
        },
        &db,
        &[],
    )
    .unwrap()
    .unwrap();
    let mut skip_pilot = JevPilot::new(FakeJev::new(vec![]), &db, PilotProfile::sharp(), 3);
    let skip_choice = skip_pilot.decide(&view_for(&rps, &board)).unwrap();
    assert!(rps.encode(&skip_choice.picks).is_ok());
    assert_eq!(skip_pilot.api().requests().len(), 0);
    let note = skip_choice.note.unwrap();
    assert_eq!(note["skipped"], true);
    assert_eq!(note["calls"], 0);
    assert_eq!(note["tokens"], 0);
    assert_eq!(note["jev_top"], Value::Null);
}

#[test]
fn many_temperature_and_natural_error() {
    let (_dir, db) = make_db(&[
        (100, "Alpha", ""),
        (101, "Beta", ""),
        (102, "Gamma", ""),
        (103, "Delta", ""),
    ]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102, 103], false, 2, 2);

    // Sharp picks top 2: indices 1 (0.8) and 2 (0.7).
    let resp = noul_resp(&[0.2, 0.8, 0.7, 0.1], 140);
    let mut sharp = JevPilot::new(
        FakeJev::new(vec![Ok(resp.clone())]),
        &db,
        PilotProfile::sharp(),
        1,
    );
    let c = sharp.decide(&view_for(&d, &board)).unwrap();
    assert_eq!(c.picks, vec![1, 2]);
    assert_eq!(c.note.unwrap()["effect"], Value::Null);

    // High temperature sometimes alters the selected pair and marks "temperature".
    let warm = PilotProfile {
        name: "warm".into(),
        temperature: 2.0,
        memory: 0.0,
        error_rate: 0.0,
    };
    let mut differed = 0;
    for seed in 0..100u64 {
        let mut p = JevPilot::new(
            FakeJev::new(vec![Ok(resp.clone())]),
            &db,
            warm.clone(),
            seed,
        );
        let c = p.decide(&view_for(&d, &board)).unwrap();
        assert!(d.encode(&c.picks).is_ok());
        let mut sorted = c.picks.clone();
        sorted.sort_unstable();
        if sorted != vec![1, 2] {
            differed += 1;
            assert_eq!(c.note.unwrap()["effect"], "temperature");
        }
    }
    assert!(
        differed > 0,
        "expected Gumbel temperature to alter Many selection"
    );

    // Multi-pick natural error always produces a legal subset and marks "error".
    let clumsy = PilotProfile {
        name: "clumsy".into(),
        temperature: 0.0,
        memory: 0.0,
        error_rate: 1.0,
    };
    let mut p = JevPilot::new(FakeJev::new(vec![Ok(resp)]), &db, clumsy, 42);
    let c = p.decide(&view_for(&d, &board)).unwrap();
    assert!(d.encode(&c.picks).is_ok());
    assert_eq!(c.note.unwrap()["effect"], "error");
}

#[test]
fn refactor_preserves_picks_and_duel_log_bytes() {
    let cards: Vec<(u32, String, String)> = (1..=260)
        .map(|i| (1000 + i, format!("Card {i:03}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);

    let card_state = |id| CardState {
        id: CardId(id),
        position: sys::POS_FACEUP,
        attack: 1500,
        defense: 1200,
        materials: 0,
        public: true,
    };
    let mut board = Board::default();
    board.players[0].grave = vec![Some(card_state(1001))];
    board.players[1].grave = vec![Some(card_state(1002))];
    board.players[0].banished = vec![Some(card_state(1003))];
    board.players[0].deck = vec![Some(card_state(1004)), Some(card_state(1005))];

    let ids_one = [1001, 1002, 1003];
    let ids_opt = [1001, 1002];
    let ids_chunked: Vec<u32> = (1..=260).map(|i| 1000 + i).collect();
    let ids_many = [1001, 1002, 1003, 1004];

    let d_one = select_card_decision(&db, &ids_one, false, 1, 1);
    let d_opt = select_card_decision(&db, &ids_opt, true, 0, 1);
    let d_chunked = select_card_decision(&db, &ids_chunked, false, 1, 1);

    let resp_one = choice_resp(
        "pick",
        &[
            (&d_one.options[0].label, 0.2),
            (&d_one.options[1].label, 0.55),
            (&d_one.options[2].label, 0.25),
        ],
        210,
    );
    let resp_opt = choice_resp(
        "pick",
        &[
            (&d_opt.options[0].label, 0.15),
            (&d_opt.options[1].label, 0.25),
            ("Do nothing", 0.60),
        ],
        190,
    );
    let label_a = d_chunked.options[0].label.clone();
    let label_b = d_chunked.options[259].label.clone();
    let mut chunked_answers1 = Map::new();
    for qid in ["pick0", "pick1"] {
        chunked_answers1.insert(
            qid.to_string(),
            json!({
                "type": "choice",
                "choice": label_a,
                "probabilities": {
                    label_a.clone(): 0.75,
                    label_b.clone(): 0.65,
                },
            }),
        );
    }
    let resp_chunked_1 = JevResponse {
        answers: chunked_answers1,
        input_tokens: 1100,
    };
    let resp_chunked_2 = choice_resp("pick", &[(&label_a, 0.35), (&label_b, 0.65)], 380);
    let resp_many = noul_resp(&[0.25, 0.85, 0.70, 0.15], 320);

    let fake = FakeJev::new(vec![
        Ok(resp_one),
        Ok(resp_opt),
        Ok(resp_chunked_1),
        Ok(resp_chunked_2),
        Ok(resp_many),
    ]);
    let mut p0 = JevPilot::new(fake, &db, PilotProfile::casual(), 42);
    let mut p1 = GreedyPilot::new(&db);

    let engine = ScriptedEngine::from_batches(vec![
        vec![select_card_msg(&ids_one, false, 1, 1)],
        vec![select_card_msg(&ids_opt, true, 0, 1)],
        vec![select_card_msg(&ids_chunked, false, 1, 1)],
        vec![select_card_msg(&ids_many, false, 1, 2)],
        vec![RawMessage {
            kind: sys::MSG_ROCK_PAPER_SCISSORS as u8,
            body: vec![0],
        }],
        vec![RawMessage {
            kind: sys::MSG_WIN as u8,
            body: vec![0, 1],
        }],
    ])
    .with_board(board);

    let start = DuelStart {
        seed: 42,
        deck_sizes: [(40, 0), (40, 0)],
        pilots: ["jev".into(), "greedy".into()],
    };
    let record = DuelRecord::start(Vec::new(), None, &start).unwrap();
    let (result, buf) =
        play_duel_with_engine(Ok(engine), &db, vec![], [&mut p0, &mut p1], record).unwrap();
    assert_eq!(
        result.outcome,
        DuelOutcome::Win {
            winner: 0,
            reason: 1
        }
    );
    assert_eq!(result.decisions, 5);
    assert_eq!(p0.api().requests().len(), 5);

    let golden: &[u8] = include_bytes!("fixtures/golden_jev_pilot_duel.jsonl");
    assert_eq!(
        buf.as_slice(),
        golden,
        "Duel log bytes diverged from pre-refactor golden fixture.\nactual:\n{}\nexpected:\n{}",
        String::from_utf8_lossy(&buf),
        String::from_utf8_lossy(golden),
    );
}

#[test]
fn large_multi_select_uses_two_calls_and_respects_min_max() {
    let cards: Vec<(u32, String, String)> = (1..=48)
        .map(|i| (4000 + i, format!("GY Card {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=48).map(|i| 4000 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 2);

    // Put high Choice probabilities on options 5 and 30 across all three chunks so
    // both survive the shortlist regardless of shuffle order.
    let label_a = d.options[5].label.clone();
    let label_b = d.options[30].label.clone();
    let mut answers1 = Map::new();
    for qid in ["pick0", "pick1", "pick2"] {
        answers1.insert(
            qid.to_string(),
            json!({
                "type": "choice",
                "choice": label_a,
                "probabilities": {
                    label_a.clone(): 0.5,
                    label_b.clone(): 0.4,
                },
            }),
        );
    }
    let resp1 = JevResponse {
        answers: answers1,
        input_tokens: 1400,
    };

    // Provide Noul answers for all 48 keys so whichever 20 are shortlisted get scored;
    // only indices 5 (0.9) and 30 (0.8) are above 0.5.
    let mut answers2 = Map::new();
    for i in 0..48usize {
        let p = match i {
            5 => 0.9,
            30 => 0.8,
            _ => 0.2,
        };
        answers2.insert(format!("o{i}"), json!({"type": "noul", "noul": p}));
    }
    let resp2 = JevResponse {
        answers: answers2,
        input_tokens: 950,
    };

    let fake = FakeJev::new(vec![Ok(resp1), Ok(resp2)]);
    let mut pilot = JevPilot::new(fake, &db, PilotProfile::sharp(), 7);
    let choice = pilot.decide(&view_for(&d, &board)).unwrap();

    assert_eq!(choice.picks, vec![5, 30]);
    assert!(d.encode(&choice.picks).is_ok());
    assert_eq!(pilot.api().requests().len(), 2);
    let note = choice.note.unwrap();
    assert_eq!(note["calls"], 2);
    assert_eq!(note["tokens"], 2350);
    assert_eq!(note["fallback"], false);
    assert_eq!(note["skipped"], false);
}

#[test]
fn large_multi_select_select_sum_falls_back_to_greedy() {
    let cards: Vec<(u32, String, String)> = (0..25)
        .map(|i| (100 + i as u32, format!("Level Card {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    // Exact sum = 8 with 1..=2 cards; options 0 and 1 have value 4 (only legal pair),
    // options 2..25 have value 3.
    let mut params = vec![3u32; 25];
    params[0] = 4;
    params[1] = 4;
    let d = select_sum_exact_decision(&db, 8, 1, 2, &params);

    // Call 1 gives uniform Choice probs; Call 2 gives all value-3 options 0.9 and
    // options 0 & 1 get 0.05, so top-ranked prefixes [x, y] sum to 6 != 8 -> GreedyPilot fallback.
    let mut answers1 = Map::new();
    for qid in ["pick0", "pick1"] {
        let mut probs = Map::new();
        for (i, opt) in d.options.iter().enumerate() {
            probs.insert(opt.label.clone(), json!(if i < 2 { 0.001 } else { 0.1 }));
        }
        answers1.insert(
            qid.to_string(),
            json!({
                "type": "choice",
                "choice": d.options[2].label,
                "probabilities": Value::Object(probs),
            }),
        );
    }
    let resp1 = JevResponse {
        answers: answers1,
        input_tokens: 700,
    };
    let mut answers2 = Map::new();
    for i in 0..25usize {
        answers2.insert(
            format!("o{i}"),
            json!({"type": "noul", "noul": if i < 2 { 0.05 } else { 0.9 }}),
        );
    }
    let resp2 = JevResponse {
        answers: answers2,
        input_tokens: 600,
    };

    let fake = FakeJev::new(vec![Ok(resp1), Ok(resp2)]);
    let mut pilot = JevPilot::new(fake, &db, PilotProfile::sharp(), 3);
    let choice = pilot.decide(&view_for(&d, &board)).unwrap();

    assert!(d.encode(&choice.picks).is_ok());
    assert_eq!(choice.picks, vec![0, 1]);
    let note = choice.note.unwrap();
    assert_eq!(note["calls"], 2);
    assert_eq!(note["tokens"], 1300);
    assert_eq!(note["fallback"], true);
    assert_eq!(note["skipped"], false);
}
