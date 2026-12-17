use anyhow::Result;
use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::data::deck::{Deck, ScriptDir};
use jev_yugioh::duel::{DuelSession, Step};
use jev_yugioh::engine::board::{Board, CardState, Side};
use jev_yugioh::engine::decision::{Decision, DecisionKind};
use jev_yugioh::engine::labels;
use jev_yugioh::engine::{DuelSetup, EngineDuel, RawMessage};
use jev_yugioh::jev::questions::{
    choice_probs, noul_probs, phase_name, query_decision, state, Recall, ScoredOptions,
    DO_NOTHING_KEY, MAX_NOULS_PER_REQUEST, MAX_QUESTIONS_PER_REQUEST,
};
use jev_yugioh::jev::{worst_case_tokens, FakeJev, JevApi, JevRequest, JevResponse};
use jev_yugioh::pilot::{DecisionView, GreedyPilot, Pilot};
use ocg_sys as sys;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

fn make_db(cards: &[(u32, &str, &str)]) -> (tempfile::TempDir, CardDb) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text,
            str1 text, str2 text, str3 text, str4 text, str5 text, str6 text, str7 text, str8 text,
            str9 text, str10 text, str11 text, str12 text, str13 text, str14 text, str15 text, str16 text);",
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
    let db = CardDb::open_dir(dir.path()).unwrap();
    (dir, db)
}

fn card(id: u32, pos: u32, public: bool) -> CardState {
    CardState {
        id: CardId(id),
        position: pos,
        attack: 2000,
        defense: 1500,
        materials: 0,
        public,
    }
}

fn select_card_decision(
    db: &CardDb,
    ids: &[u32],
    cancelable: bool,
    min: u32,
    max: u32,
) -> Decision {
    let mut body = vec![0u8 /* player 0 */, u8::from(cancelable)];
    body.extend_from_slice(&min.to_le_bytes());
    body.extend_from_slice(&max.to_le_bytes());
    body.extend_from_slice(&(ids.len() as u32).to_le_bytes());
    for (i, &id) in ids.iter().enumerate() {
        body.extend_from_slice(&id.to_le_bytes());
        body.push(0); // controller 0
        body.push(sys::LOCATION_HAND as u8);
        body.extend_from_slice(&(i as u32).to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes()); // pos
    }
    let msg = RawMessage {
        kind: sys::MSG_SELECT_CARD as u8,
        body,
    };
    Decision::parse(&msg, db, &[]).unwrap().unwrap()
}

fn view_for<'a>(
    decision: &'a Decision,
    board: &'a Board,
    prompt: Option<&'a str>,
) -> DecisionView<'a> {
    DecisionView {
        decision,
        turn: 3,
        phase: 0x04, // PHASE_MAIN1
        life_points: [8000, 7200],
        me: decision.player,
        board,
        prompt,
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

/// Offline `JevApi` double that answers every incoming Choice or Noul question
/// uniformly so multi-call plans can be exercised on arbitrary decisions.
struct EchoJev;

impl JevApi for EchoJev {
    fn ask(&mut self, req: &JevRequest) -> Result<JevResponse> {
        let mut answers = Map::new();
        for (qid, qval) in &req.questions {
            match qval.get("type").and_then(Value::as_str) {
                Some("choice") => {
                    let criteria = qval["criteria"].as_object().unwrap();
                    let n = criteria.len().max(1) as f64;
                    let mut probs = Map::new();
                    let mut first_key = String::new();
                    for (i, k) in criteria.keys().enumerate() {
                        if i == 0 {
                            first_key = k.clone();
                        }
                        probs.insert(k.clone(), json!(1.0 / n));
                    }
                    answers.insert(
                        qid.clone(),
                        json!({
                            "type": "choice",
                            "choice": first_key,
                            "probabilities": Value::Object(probs),
                        }),
                    );
                }
                Some("noul") => {
                    answers.insert(qid.clone(), json!({"type": "noul", "noul": 0.6}));
                }
                other => panic!("unexpected question type: {other:?}"),
            }
        }
        Ok(JevResponse {
            answers,
            input_tokens: 100,
        })
    }
}

#[test]
fn opponent_set_card_is_never_named() {
    let (_dir, db) = make_db(&[
        (100, "My Monster", "My effect"),
        (200, "Secret Trap", "Trap text"),
        (201, "Secret Set Monster", "Monster text"),
        (202, "Secret Hand Card", "Hand text"),
        (203, "Secret Deck Card", "Deck text"),
        (204, "Secret Extra Card", "Extra text"),
        (205, "Secret Banished Card", "Banished text"),
        (206, "Public Opponent Monster", "Public text"),
    ]);
    let mut board = Board::default();
    board.players[0].monsters = vec![Some(card(100, sys::POS_FACEUP_ATTACK, true))];
    board.players[1].spells = vec![Some(card(200, sys::POS_FACEDOWN_DEFENSE, false))];
    board.players[1].monsters = vec![
        Some(card(201, sys::POS_FACEDOWN_DEFENSE, false)),
        Some(card(206, sys::POS_FACEUP_ATTACK, true)),
    ];
    board.players[1].hand = vec![Some(card(202, 0, false))];
    board.players[1].deck = vec![Some(card(203, 0, false))];
    board.players[1].extra = vec![Some(card(204, 0, false))];
    board.players[1].banished = vec![Some(card(205, sys::POS_FACEDOWN, false))];

    let d = select_card_decision(&db, &[100], false, 1, 1);
    let st = state(&view_for(&d, &board, None), &db, Recall::FULL);
    let serialized = serde_json::to_string(&st).unwrap();

    for secret in [
        "Secret Trap",
        "Secret Set Monster",
        "Secret Hand Card",
        "Secret Deck Card",
        "Secret Extra Card",
        "Secret Banished Card",
    ] {
        assert!(
            !serialized.contains(secret),
            "leaked {secret} in {serialized}"
        );
    }
    assert!(serialized.contains("face-down card"), "{serialized}");
    assert!(
        serialized.contains("Public Opponent Monster"),
        "{serialized}"
    );
}

#[test]
fn opponent_hand_is_a_count() {
    let (_dir, db) = make_db(&[(100, "My Card", "t"), (200, "Hidden Hand", "h")]);
    let mut board = Board::default();
    board.players[1].hand = vec![
        Some(card(200, 0, false)),
        Some(card(200, 0, false)),
        Some(card(200, 0, false)),
    ];
    let d = select_card_decision(&db, &[100], false, 1, 1);
    let st = state(&view_for(&d, &board, None), &db, Recall::FULL);
    assert_eq!(st["opponent_hand_count"], 3);
    assert!(st.get("opponent_hand").is_none());
    assert!(!serde_json::to_string(&st).unwrap().contains("Hidden Hand"));
}

#[test]
fn recall_drops_sections() {
    let (_dir, db) = make_db(&[(100, "Alpha", "a"), (101, "Beta", "b")]);
    let mut board = Board::default();
    board.players[0].grave = vec![Some(card(100, 0, true))];
    board.players[1].grave = vec![Some(card(101, 0, true))];
    board.players[0].banished = vec![Some(card(100, sys::POS_FACEUP, true))];
    board.players[0].deck = vec![Some(card(101, 0, false)), Some(card(100, 0, false))];

    let d = select_card_decision(&db, &[100], false, 1, 1);
    let v = view_for(&d, &board, None);

    let full = state(&v, &db, Recall::FULL);
    assert!(full.get("your_graveyard").is_some());
    assert!(full.get("opponent_graveyard").is_some());
    assert!(full.get("banished").is_some());
    assert_eq!(full["your_deck"], json!(["Alpha x1", "Beta x1"]));
    assert_eq!(full["your_deck_count"], 2);

    let dropped = state(
        &v,
        &db,
        Recall {
            graves: false,
            banished: false,
            my_deck: false,
        },
    );
    assert!(dropped.get("your_graveyard").is_none());
    assert!(dropped.get("opponent_graveyard").is_none());
    assert!(dropped.get("banished").is_none());
    assert!(dropped.get("your_deck").is_none());
    assert_eq!(dropped["your_deck_count"], 2);

    assert_eq!(phase_name(0x04), "Main Phase 1");
    assert_eq!(
        serde_json::to_value(Recall::FULL).unwrap(),
        json!({"graves": true, "banished": true, "my_deck": true})
    );
}

#[test]
fn one_plan_uses_labels_in_given_order() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 1);
    let order = [2, 0, 1];
    let mut fake = FakeJev::new(vec![Ok(choice_resp(
        "pick",
        &[
            (&d.options[0].label, 0.2),
            (&d.options[1].label, 0.3),
            (&d.options[2].label, 0.5),
        ],
        150,
    ))]);

    let res = query_decision(
        &mut fake,
        &view_for(&d, &board, None),
        &db,
        Recall::FULL,
        &order,
    )
    .unwrap();
    assert_eq!(res.plan, "one");
    assert_eq!(res.calls.len(), 1);
    assert_eq!(res.total_tokens, 150);

    let criteria = res.calls[0].request.questions["pick"]["criteria"]
        .as_object()
        .unwrap();
    let keys: Vec<&str> = criteria.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            d.options[2].label.as_str(),
            d.options[0].label.as_str(),
            d.options[1].label.as_str(),
        ]
    );
    match res.scored {
        ScoredOptions::Choice {
            indices,
            probs,
            optional,
        } => {
            assert_eq!(indices, vec![2, 0, 1]);
            assert!(!optional);
            assert!((probs[0] - 0.5).abs() < 1e-9);
            assert!((probs[1] - 0.2).abs() < 1e-9);
            assert!((probs[2] - 0.3).abs() < 1e-9);
        }
        other => panic!("expected ScoredOptions::Choice, got {other:?}"),
    }
}

#[test]
fn optional_pick_adds_do_nothing() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101], true, 0, 1);
    let mut fake = FakeJev::new(vec![Ok(choice_resp(
        "pick",
        &[
            (&d.options[0].label, 0.1),
            (&d.options[1].label, 0.2),
            (DO_NOTHING_KEY, 0.7),
        ],
        90,
    ))]);

    let res = query_decision(
        &mut fake,
        &view_for(&d, &board, None),
        &db,
        Recall::FULL,
        &[1, 0],
    )
    .unwrap();
    assert_eq!(res.plan, "one");
    assert_eq!(res.calls.len(), 1);
    let criteria = res.calls[0].request.questions["pick"]["criteria"]
        .as_object()
        .unwrap();
    let keys: Vec<&str> = criteria.keys().map(String::as_str).collect();
    assert_eq!(keys.last().copied(), Some(DO_NOTHING_KEY));
    assert_eq!(keys.len(), 3);
    match res.scored {
        ScoredOptions::Choice {
            indices,
            probs,
            optional,
        } => {
            assert_eq!(indices, vec![1, 0]);
            assert!(optional);
            assert_eq!(probs.len(), 3);
            assert!((probs[2] - 0.7).abs() < 1e-9);
        }
        other => panic!("expected ScoredOptions::Choice, got {other:?}"),
    }
}

#[test]
fn three_hundred_options_are_chunked() {
    let cards: Vec<(u32, String, String)> = (1..=300)
        .map(|i| (1000 + i, format!("Card {i:03}"), format!("Text {i}")))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=300).map(|i| 1000 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 1);
    let order: Vec<usize> = (0..300).collect();

    let label_a = d.options[0].label.clone();
    let label_b = d.options[255].label.clone();
    let mut answers1 = Map::new();
    answers1.insert(
        "pick0".into(),
        json!({"type": "choice", "choice": label_a, "probabilities": {label_a.clone(): 0.9}}),
    );
    answers1.insert(
        "pick1".into(),
        json!({"type": "choice", "choice": label_b, "probabilities": {label_b.clone(): 0.8}}),
    );
    let resp1 = JevResponse {
        answers: answers1,
        input_tokens: 1200,
    };
    let resp2 = choice_resp("pick", &[(&label_a, 0.3), (&label_b, 0.7)], 400);
    let mut fake = FakeJev::new(vec![Ok(resp1), Ok(resp2)]);

    let res = query_decision(
        &mut fake,
        &view_for(&d, &board, None),
        &db,
        Recall::FULL,
        &order,
    )
    .unwrap();
    assert_eq!(res.plan, "chunked");
    assert_eq!(res.calls.len(), 2);
    assert_eq!(res.total_tokens, 1600);

    let first = &res.calls[0].request;
    assert_eq!(first.questions.len(), 2);
    assert_eq!(
        first.questions["pick0"]["criteria"]
            .as_object()
            .unwrap()
            .len(),
        255
    );
    assert_eq!(
        first.questions["pick1"]["criteria"]
            .as_object()
            .unwrap()
            .len(),
        45
    );

    let second = &res.calls[1].request;
    assert_eq!(second.questions.len(), 1);
    assert_eq!(
        second.questions["pick"]["criteria"]
            .as_object()
            .unwrap()
            .len(),
        2
    );

    match res.scored {
        ScoredOptions::Choice {
            indices,
            probs,
            optional,
        } => {
            assert_eq!(indices, vec![0, 255]);
            assert!(!optional);
            assert!((probs[0] - 0.3).abs() < 1e-9);
            assert!((probs[1] - 0.7).abs() < 1e-9);
        }
        other => panic!("expected ScoredOptions::Choice, got {other:?}"),
    }
}

#[test]
fn chunked_call_2_propagates_trimmed_recall_and_fits_limits() {
    let cards: Vec<(u32, String, String)> = (1..=300)
        .map(|i| {
            (
                1000 + i,
                format!("Very Long Archetype Card Name {i:03}"),
                String::new(),
            )
        })
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let ids: Vec<u32> = (1..=300).map(|i| 1000 + i).collect();
    let d = select_card_decision(&db, &ids, true, 0, 1);
    let order: Vec<usize> = (0..300).collect();

    // Huge graveyard pushes Call 1 past QUESTION_TOKEN_LIMIT under Recall::FULL;
    // dropping memory makes both Call 1 and Call 2 fit, and Call 2 must inherit
    // the trimmed recall rather than re-adding memory sections.
    let mut big_grave_board = Board::default();
    big_grave_board.players[0].grave = vec![Some(card(1001, 0, true)); 4_000];
    let full_st = state(&view_for(&d, &big_grave_board, None), &db, Recall::FULL);
    assert!(
        serde_json::to_vec(&full_st).unwrap().len() / 2 > 30_000,
        "test setup must exceed QUESTION_TOKEN_LIMIT under Recall::FULL"
    );

    let mut echo = EchoJev;
    let res = query_decision(
        &mut echo,
        &view_for(&d, &big_grave_board, None),
        &db,
        Recall::FULL,
        &order,
    )
    .unwrap();
    assert_eq!(res.plan, "chunked");
    assert_eq!(res.calls.len(), 2);
    for (ci, call) in res.calls.iter().enumerate() {
        assert!(
            call.request.state.get("your_graveyard").is_none(),
            "call {ci} should keep memory dropped"
        );
        assert!(
            worst_case_tokens(&call.request) <= 60_000,
            "call {ci} exceeded request token limit"
        );
    }
    assert!(worst_case_tokens(&res.calls[1].request) <= 30_000);
}

#[test]
fn multi_pick_is_one_noul_per_option() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 2);
    let mut fake = FakeJev::new(vec![Ok(noul_resp(&[0.2, 0.9, 0.6], 210))]);

    let res = query_decision(
        &mut fake,
        &view_for(&d, &board, Some("Select cards")),
        &db,
        Recall::FULL,
        &[2, 0, 1],
    )
    .unwrap();
    assert_eq!(res.plan, "many");
    assert_eq!(res.calls.len(), 1);
    assert_eq!(res.total_tokens, 210);
    assert_eq!(
        res.scored,
        ScoredOptions::Multi {
            probs: vec![0.2, 0.9, 0.6]
        }
    );

    let req = &res.calls[0].request;
    assert_eq!(req.questions.len(), 3);
    let expected_opts: Vec<&str> = [2, 0, 1]
        .iter()
        .map(|&i| d.options[i].label.as_str())
        .collect();
    let state_opts: Vec<&str> = req.state["selection_options"]
        .as_array()
        .expect("Plan::Many must place selection_options once in state")
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(state_opts, expected_opts);
    let state_json = serde_json::to_string(&req.state).unwrap();
    for label in &expected_opts {
        assert_eq!(
            state_json.matches(label).count(),
            1,
            "state should contain option label '{label}' exactly once: {state_json}"
        );
    }

    for i in 0..3 {
        let q = &req.questions[&format!("o{i}")];
        assert_eq!(q["type"], "noul");
        assert!(q["instructions"]["question"]
            .as_str()
            .unwrap()
            .contains(&d.options[i].label));
        assert_eq!(q["instructions"]["focus"], "Select cards");
        let select = q["instructions"]["select"].as_str().unwrap();
        assert!(
            select.contains('1') && select.contains('2'),
            "select wording should mention min=1 and max=2: {select}"
        );
        assert!(
            select.contains("`selection_options`"),
            "select wording should point to `selection_options`: {select}"
        );
        assert!(
            q["instructions"].get("options").is_none(),
            "Noul instructions must not repeat options list: {q}"
        );
    }
}

#[test]
fn many_plan_request_bytes_grow_linearly() {
    let cards: Vec<(u32, String, String)> = (1..=20)
        .map(|i| (2000 + i, format!("Monster Card {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let mut echo = EchoJev;

    let ids10: Vec<u32> = (1..=10).map(|i| 2000 + i).collect();
    let d10 = select_card_decision(&db, &ids10, false, 1, 2);
    let order10: Vec<usize> = (0..10).rev().collect();
    let res10 = query_decision(
        &mut echo,
        &view_for(&d10, &board, None),
        &db,
        Recall::FULL,
        &order10,
    )
    .unwrap();
    assert_eq!(res10.plan, "many");

    let ids20: Vec<u32> = (1..=20).map(|i| 2000 + i).collect();
    let d20 = select_card_decision(&db, &ids20, false, 1, 2);
    let order20: Vec<usize> = (0..20).rev().collect();
    let res20 = query_decision(
        &mut echo,
        &view_for(&d20, &board, None),
        &db,
        Recall::FULL,
        &order20,
    )
    .unwrap();
    assert_eq!(res20.plan, "many");

    let bytes10 = serde_json::to_vec(&res10.calls[0].request).unwrap().len() as f64;
    let bytes20 = serde_json::to_vec(&res20.calls[0].request).unwrap().len() as f64;
    assert!(
        bytes20 < 2.3 * bytes10,
        "Plan::Many should grow linearly: 10 opts={bytes10} B, 20 opts={bytes20} B (ratio={:.2}x)",
        bytes20 / bytes10
    );
}

#[test]
fn multi_select_at_or_below_20_stays_single_noul_call() {
    assert_eq!(MAX_NOULS_PER_REQUEST, 20);
    let cards: Vec<(u32, String, String)> = (1..=20)
        .map(|i| (2100 + i, format!("Small Option {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=20).map(|i| 2100 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 2);
    let order: Vec<usize> = (0..20).collect();

    let mut echo = EchoJev;
    let res = query_decision(
        &mut echo,
        &view_for(&d, &board, None),
        &db,
        Recall::FULL,
        &order,
    )
    .unwrap();
    assert_eq!(res.plan, "many");
    assert_eq!(res.calls.len(), 1);
    assert_eq!(res.calls[0].request.questions.len(), 20);
    assert_eq!(
        res.calls[0].request.state["selection_options"]
            .as_array()
            .unwrap()
            .len(),
        20
    );
    match res.scored {
        ScoredOptions::Multi { probs } => assert_eq!(probs.len(), 20),
        other => panic!("expected ScoredOptions::Multi, got {other:?}"),
    }
}

#[test]
fn multi_select_over_20_shortlists_then_scores() {
    let cards: Vec<(u32, String, String)> = (1..=48)
        .map(|i| (2200 + i, format!("Grave Card {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=48).map(|i| 2200 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 2);
    let order: Vec<usize> = (0..48).collect();

    // 3 chunks: 0..20, 20..40, 40..48. ceil(20/3) = 7 -> 7 + 7 + 6 = 20 total.
    let expected_c0 = [19usize, 18, 17, 16, 15, 14, 13];
    let expected_c1 = [39usize, 38, 37, 36, 35, 34, 33];
    let expected_c2 = [47usize, 46, 45, 44, 43, 42];
    let mut expected_shortlist = Vec::new();
    expected_shortlist.extend_from_slice(&expected_c0);
    expected_shortlist.extend_from_slice(&expected_c1);
    expected_shortlist.extend_from_slice(&expected_c2);
    assert_eq!(expected_shortlist.len(), 20);

    let chunk_answer = |ranked_top: &[usize], range: std::ops::Range<usize>| {
        let mut prob_map = Map::new();
        for idx in range {
            let p = match ranked_top.iter().position(|&x| x == idx) {
                Some(pos) => 0.20 - (pos as f64) * 0.01,
                None => 0.001,
            };
            prob_map.insert(d.options[idx].label.clone(), json!(p));
        }
        json!({
            "type": "choice",
            "choice": d.options[ranked_top[0]].label,
            "probabilities": Value::Object(prob_map),
        })
    };
    let mut answers1 = Map::new();
    answers1.insert("pick0".into(), chunk_answer(&expected_c0, 0..20));
    answers1.insert("pick1".into(), chunk_answer(&expected_c1, 20..40));
    answers1.insert("pick2".into(), chunk_answer(&expected_c2, 40..48));
    let resp1 = JevResponse {
        answers: answers1,
        input_tokens: 1500,
    };

    let mut answers2 = Map::new();
    for &idx in &expected_shortlist {
        let p = match idx {
            19 => 0.9,
            39 => 0.8,
            _ => 0.3,
        };
        answers2.insert(format!("o{idx}"), json!({"type": "noul", "noul": p}));
    }
    let resp2 = JevResponse {
        answers: answers2,
        input_tokens: 1100,
    };

    let mut fake = FakeJev::new(vec![Ok(resp1), Ok(resp2)]);
    let res = query_decision(
        &mut fake,
        &view_for(&d, &board, Some("Return cards to Deck")),
        &db,
        Recall::FULL,
        &order,
    )
    .unwrap();

    assert_eq!(res.plan, "many_shortlist");
    assert_eq!(res.calls.len(), 2);
    assert_eq!(res.total_tokens, 2600);

    // Call 1: 3 Choice chunks of sizes 20, 20, 8 in one request.
    let call1 = &res.calls[0].request;
    assert_eq!(call1.questions.len(), 3);
    assert!(call1.state.get("selection_options").is_none());
    assert_eq!(
        call1.questions["pick0"]["criteria"]
            .as_object()
            .unwrap()
            .len(),
        20
    );
    assert_eq!(
        call1.questions["pick1"]["criteria"]
            .as_object()
            .unwrap()
            .len(),
        20
    );
    assert_eq!(
        call1.questions["pick2"]["criteria"]
            .as_object()
            .unwrap()
            .len(),
        8
    );

    // Call 2: 20 Noul questions for the shortlisted options, labels once in state.
    let call2 = &res.calls[1].request;
    assert_eq!(call2.questions.len(), 20);
    let expected_labels: Vec<&str> = expected_shortlist
        .iter()
        .map(|&i| d.options[i].label.as_str())
        .collect();
    let state_labels: Vec<&str> = call2.state["selection_options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(state_labels, expected_labels);
    for &idx in &expected_shortlist {
        let q = &call2.questions[&format!("o{idx}")];
        assert_eq!(q["type"], "noul");
        assert!(q["instructions"].get("options").is_none());
    }

    let ScoredOptions::Multi { probs } = res.scored else {
        panic!("expected ScoredOptions::Multi");
    };
    assert_eq!(probs.len(), 48);
    assert_eq!(probs[19], 0.9);
    assert_eq!(probs[39], 0.8);
    for (idx, &p) in probs.iter().enumerate() {
        if expected_shortlist.contains(&idx) {
            assert!(p > 0.0, "shortlisted option {idx} should be scored");
        } else {
            assert_eq!(p, 0.0, "unshortlisted option {idx} must have prob 0.0");
        }
    }
}

#[test]
fn multi_select_shortlist_tops_up_when_tail_chunk_leaves_shortlist_below_min() {
    let cards: Vec<(u32, String, String)> = (1..=41)
        .map(|i| (2300 + i, format!("Tail Card {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=41).map(|i| 2300 + i).collect();
    // 41 options -> chunks of 20, 20, 1; ceil(20/3) = 7 -> pass 1 yields 7+7+1 = 15 < min (18).
    let d = select_card_decision(&db, &ids, false, 18, 20);
    let order: Vec<usize> = (0..41).collect();

    let mut echo = EchoJev;
    let res = query_decision(
        &mut echo,
        &view_for(&d, &board, None),
        &db,
        Recall::FULL,
        &order,
    )
    .unwrap();
    assert_eq!(res.plan, "many_shortlist");
    assert_eq!(res.calls.len(), 2);
    assert_eq!(res.calls[1].request.questions.len(), 18);
    assert_eq!(
        res.calls[1].request.state["selection_options"]
            .as_array()
            .unwrap()
            .len(),
        18
    );
    let ScoredOptions::Multi { probs } = res.scored else {
        panic!("expected ScoredOptions::Multi");
    };
    assert_eq!(probs.len(), 41);
    assert_eq!(probs.iter().filter(|&&p| p > 0.0).count(), 18);
}

#[test]
fn multi_select_with_min_over_20_skips_with_zero_calls() {
    let cards: Vec<(u32, String, String)> = (1..=40)
        .map(|i| (2400 + i, format!("Min Card {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();
    let ids: Vec<u32> = (1..=40).map(|i| 2400 + i).collect();
    let d = select_card_decision(&db, &ids, false, 25, 30);
    let order: Vec<usize> = (0..40).collect();

    let mut fake = FakeJev::new(vec![]);
    let res = query_decision(
        &mut fake,
        &view_for(&d, &board, None),
        &db,
        Recall::FULL,
        &order,
    )
    .unwrap();
    assert_eq!(res.scored, ScoredOptions::Skipped);
    assert_eq!(res.plan, "skip");
    assert!(res.calls.is_empty());
    assert_eq!(res.total_tokens, 0);
    assert!(fake.requests().is_empty());
}

#[test]
fn multi_select_over_64_chunks_skips_with_zero_calls() {
    // 80 options -> 4 chunks of 20 (well below 64 questions), so shortlist-then-score succeeds.
    let cards80: Vec<(u32, String, String)> = (1..=80)
        .map(|i| (3000 + i, format!("Option {i:02}"), String::new()))
        .collect();
    let refs80: Vec<(u32, &str, &str)> = cards80
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir80, db80) = make_db(&refs80);
    let board = Board::default();
    let ids80: Vec<u32> = (1..=80).map(|i| 3000 + i).collect();
    let d80 = select_card_decision(&db80, &ids80, false, 1, 2);
    let order80: Vec<usize> = (0..80).collect();

    let mut echo = EchoJev;
    let res80 = query_decision(
        &mut echo,
        &view_for(&d80, &board, None),
        &db80,
        Recall::FULL,
        &order80,
    )
    .unwrap();
    assert_eq!(res80.plan, "many_shortlist");
    assert_eq!(res80.calls.len(), 2);
    assert_eq!(res80.calls[0].request.questions.len(), 4);
    assert_eq!(res80.calls[1].request.questions.len(), 20);

    // 1,281 options -> 65 chunks > MAX_QUESTIONS_PER_REQUEST (64) -> Skipped with 0 calls.
    assert_eq!(MAX_QUESTIONS_PER_REQUEST, 64);
    let (_dir1, db1) = make_db(&[(3900, "Repeated", "")]);
    let ids1281 = vec![3900u32; 1_281];
    let d1281 = select_card_decision(&db1, &ids1281, false, 1, 2);
    let order1281: Vec<usize> = (0..1_281).collect();
    let mut fake = FakeJev::new(vec![]);
    let res1281 = query_decision(
        &mut fake,
        &view_for(&d1281, &board, None),
        &db1,
        Recall::FULL,
        &order1281,
    )
    .unwrap();
    assert_eq!(res1281.scored, ScoredOptions::Skipped);
    assert_eq!(res1281.plan, "skip");
    assert!(res1281.calls.is_empty());
    assert_eq!(res1281.total_tokens, 0);
    assert!(fake.requests().is_empty());
}

#[test]
fn multi_select_shortlist_enforces_size_guard_on_call_2() {
    let cards: Vec<(u32, String, String)> = (1..=48)
        .map(|i| {
            (
                2500 + i,
                format!("Very Long Archetype Card Name {i:02}"),
                String::new(),
            )
        })
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let ids: Vec<u32> = (1..=48).map(|i| 2500 + i).collect();
    let d = select_card_decision(&db, &ids, false, 1, 2);
    let order: Vec<usize> = (0..48).collect();

    // Huge graveyard pushes Call 1 past QUESTION_TOKEN_LIMIT under Recall::FULL;
    // dropping memory makes both Call 1 and Call 2 fit, and Call 2 inherits EMPTY_RECALL.
    let mut big_grave_board = Board::default();
    big_grave_board.players[0].grave = vec![Some(card(2501, 0, true)); 4_000];
    let full_st = state(&view_for(&d, &big_grave_board, None), &db, Recall::FULL);
    assert!(
        serde_json::to_vec(&full_st).unwrap().len() / 2 > 30_000,
        "test setup must exceed QUESTION_TOKEN_LIMIT under Recall::FULL"
    );

    let mut echo = EchoJev;
    let res = query_decision(
        &mut echo,
        &view_for(&d, &big_grave_board, None),
        &db,
        Recall::FULL,
        &order,
    )
    .unwrap();
    assert_eq!(res.plan, "many_shortlist");
    assert_eq!(res.calls.len(), 2);
    for (ci, call) in res.calls.iter().enumerate() {
        assert!(
            call.request.state.get("your_graveyard").is_none(),
            "call {ci} should keep memory dropped"
        );
        assert!(
            worst_case_tokens(&call.request) <= 60_000,
            "call {ci} exceeded request limit"
        );
    }
}

#[test]
fn fits_limits_uses_calibrated_per_question_token_bound() {
    let (_dir, db) = make_db(&[(100, "Very Long Archetype Card Name", "Short text")]);
    let d = select_card_decision(&db, &[100, 100], false, 1, 1);

    // ~2,200 cards in hand (~70 KB): under bytes/3 (~23k <= 30k) it would slip past
    // QUESTION_TOKEN_LIMIT, but under the calibrated worst_case_tokens (~35k > 30k)
    // it must be rejected (and since hand is non-memory, it falls back to Skipped).
    let mut big_hand_board = Board::default();
    big_hand_board.players[0].hand = vec![Some(card(100, 0, false)); 2_200];
    let st = state(&view_for(&d, &big_hand_board, None), &db, Recall::FULL);
    let state_bytes = serde_json::to_vec(&st).unwrap().len() as u64;
    assert!(
        state_bytes.div_ceil(3) < 30_000 && state_bytes.div_ceil(2) > 30_000,
        "test setup should sit between bytes/3 and bytes/2 of 30k (state_bytes={state_bytes})"
    );
    let mut fake = FakeJev::new(vec![]);
    let res = query_decision(
        &mut fake,
        &view_for(&d, &big_hand_board, None),
        &db,
        Recall::FULL,
        &[0, 1],
    )
    .unwrap();
    assert_eq!(res.scored, ScoredOptions::Skipped);
    assert_eq!(res.plan, "skip");
    assert!(res.calls.is_empty());
}

#[test]
fn size_guard_drops_memory_then_skips_when_oversized() {
    let (_dir, db) = make_db(&[(100, "Very Long Archetype Card Name", "Short text")]);
    let d = select_card_decision(&db, &[100, 100], false, 1, 1);

    // 1. Huge graveyard pushes single question + state past 30,000 tokens;
    //    dropping memory sections makes it fit.
    let mut big_grave_board = Board::default();
    big_grave_board.players[0].grave = vec![Some(card(100, 0, true)); 4_000];
    let mut echo = EchoJev;
    let res = query_decision(
        &mut echo,
        &view_for(&d, &big_grave_board, None),
        &db,
        Recall::FULL,
        &[0, 1],
    )
    .unwrap();
    assert_eq!(res.plan, "one");
    assert_eq!(res.calls.len(), 1);
    let req = &res.calls[0].request;
    assert!(req.state.get("your_graveyard").is_none());
    assert!(req.state.get("opponent_graveyard").is_none());
    assert!(req.state.get("banished").is_none());
    assert!(req.state.get("your_deck").is_none());
    assert!(worst_case_tokens(req) <= 30_000);

    // 2. Huge hand (non-memory) still exceeds 30,000 tokens without memory -> Skipped.
    let mut big_hand_board = Board::default();
    big_hand_board.players[0].hand = vec![Some(card(100, 0, false)); 4_000];
    let mut fake = FakeJev::new(vec![]);
    let skipped = query_decision(
        &mut fake,
        &view_for(&d, &big_hand_board, None),
        &db,
        Recall::FULL,
        &[0, 1],
    )
    .unwrap();
    assert_eq!(skipped.scored, ScoredOptions::Skipped);
    assert_eq!(skipped.plan, "skip");
    assert!(skipped.calls.is_empty());
    assert_eq!(skipped.total_tokens, 0);
}

#[test]
fn sort_is_skipped() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", "")]);
    let board = Board::default();
    let mut body = vec![0u8];
    body.extend_from_slice(&2u32.to_le_bytes());
    for (i, code) in [100u32, 101].into_iter().enumerate() {
        body.extend_from_slice(&code.to_le_bytes());
        body.push(0);
        body.extend_from_slice(&sys::LOCATION_HAND.to_le_bytes());
        body.extend_from_slice(&(i as u32).to_le_bytes());
    }
    let sort_card = Decision::parse(
        &RawMessage {
            kind: sys::MSG_SORT_CARD as u8,
            body: body.clone(),
        },
        &db,
        &[],
    )
    .unwrap()
    .unwrap();
    let sort_chain = Decision::parse(
        &RawMessage {
            kind: sys::MSG_SORT_CHAIN as u8,
            body,
        },
        &db,
        &[],
    )
    .unwrap()
    .unwrap();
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

    for (dec, ord) in [
        (&sort_card, &[0usize, 1][..]),
        (&sort_chain, &[0, 1][..]),
        (&rps, &[0, 1, 2][..]),
    ] {
        let mut fake = FakeJev::new(vec![]);
        let res = query_decision(
            &mut fake,
            &view_for(dec, &board, None),
            &db,
            Recall::FULL,
            ord,
        )
        .unwrap();
        assert_eq!(res.scored, ScoredOptions::Skipped);
        assert_eq!(res.plan, "skip");
        assert!(res.calls.is_empty());
        assert_eq!(res.total_tokens, 0);
    }
}

#[test]
fn choice_and_noul_prob_helpers_parse_and_renormalize() {
    let mut answers = Map::new();
    answers.insert(
        "pick".into(),
        json!({"type": "choice", "choice": "A", "probabilities": {"A": 0.6, "B": 0.2}}),
    );
    answers.insert("o0".into(), json!({"type": "noul", "noul": 0.8}));
    answers.insert("o1".into(), json!({"type": "noul", "noul": 0.25}));
    let resp = JevResponse {
        answers,
        input_tokens: 100,
    };

    let probs = choice_probs(&resp, "pick", &["A".into(), "B".into(), "Missing".into()]).unwrap();
    assert!((probs[0] - 0.75).abs() < 1e-9);
    assert!((probs[1] - 0.25).abs() < 1e-9);
    assert_eq!(probs[2], 0.0);
    assert!(choice_probs(&resp, "absent", &["A".into()]).is_err());

    let np = noul_probs(&resp, 2).unwrap();
    assert_eq!(np, vec![0.8, 0.25]);
    assert!(noul_probs(&resp, 3).is_err());
}

#[test]
fn every_request_fits_limits() {
    let long_text = "If this card is Normal or Special Summoned: You can add 1 archetype card from your Deck to your hand, then you can Special Summon 1 monster from your GY. You can only use each effect of this card once per turn.";
    let mut cards: Vec<(u32, String, String)> = (1..=80)
        .map(|i| (10_000 + i, format!("Sample Monster {i}"), long_text.into()))
        .collect();
    // Cards matched by announce_card_32292.bin's ISCODE filter.
    cards.push((
        14558127,
        "Ash Blossom & Joyous Spring".into(),
        long_text.into(),
    ));
    cards.push((42141493, "Mulcharmy Fuwalos".into(), long_text.into()));
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);

    let full_side = || Side {
        hand: (1..=8).map(|i| Some(card(10_000 + i, 0, false))).collect(),
        monsters: (1..=7)
            .map(|i| Some(card(10_010 + i, sys::POS_FACEUP_ATTACK, true)))
            .collect(),
        spells: (1..=8)
            .map(|i| Some(card(10_020 + i, sys::POS_FACEUP_ATTACK, true)))
            .collect(),
        grave: (1..=20).map(|i| Some(card(10_030 + i, 0, true))).collect(),
        banished: (1..=10)
            .map(|i| Some(card(10_050 + i, sys::POS_FACEUP, true)))
            .collect(),
        deck: (1..=40)
            .map(|i| Some(card(10_000 + ((i % 15) + 1), 0, false)))
            .collect(),
        extra: (1..=15).map(|i| Some(card(10_060 + i, 0, false))).collect(),
    };
    let board = Board {
        players: [full_side(), full_side()],
    };
    let mut known: Vec<CardId> = (1..=80).map(|i| CardId(10_000 + i)).collect();
    known.extend([CardId(14558127), CardId(42141493)]);

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/decisions");
    let mut checked = 0usize;
    let mut echo = EchoJev;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("bin") {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        let msg = RawMessage {
            kind: bytes[0],
            body: bytes[1..].to_vec(),
        };
        let decision = Decision::parse(&msg, &db, &known).unwrap().unwrap();
        let order: Vec<usize> = (0..decision.options.len()).collect();
        let v = view_for(&decision, &board, Some("Select the card(s) to activate"));
        let res = query_decision(&mut echo, &v, &db, Recall::FULL, &order).unwrap();
        for call in &res.calls {
            let req = &call.request;
            assert!(
                req.questions.len() <= MAX_QUESTIONS_PER_REQUEST,
                "{}: questions.len()={} > {MAX_QUESTIONS_PER_REQUEST}",
                path.display(),
                req.questions.len()
            );
            let total = worst_case_tokens(req);
            assert!(
                total < 64_000,
                "{}: total worst_case_tokens={total} >= 64_000",
                path.display()
            );
            for (qid, qval) in &req.questions {
                let mut single_q = Map::new();
                single_q.insert(qid.clone(), qval.clone());
                let single = JevRequest {
                    state: req.state.clone(),
                    questions: single_q,
                };
                let q_tokens = worst_case_tokens(&single);
                assert!(
                    q_tokens < 32_000,
                    "{} ({qid}): single question tokens={q_tokens} >= 32_000",
                    path.display()
                );
            }
        }
        checked += 1;
    }
    assert!(checked >= 15, "expected captured fixtures, found {checked}");
}

#[test]
fn pendulum_zone_only_for_faceup_pendulum_monster() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.cdb");
    let c = Connection::open(&path).unwrap();
    let pend = sys::TYPE_MONSTER | sys::TYPE_EFFECT | sys::TYPE_PENDULUM;
    c.execute_batch(&format!(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);
         INSERT INTO datas VALUES (100, 3, 0, 0, {}, 0, 0, 0, 0, 0, 0);
         INSERT INTO datas VALUES (101, 3, 0, 0, {}, 1800, 1200, 4, 1, 1, 0);
         INSERT INTO texts VALUES (100, 'Infinite Impermanence', '');
         INSERT INTO texts VALUES (101, 'Stargazer Magician', '');",
        sys::TYPE_TRAP,
        pend,
    ))
    .unwrap();
    let db = CardDb::open(&path).unwrap();

    let mut board = Board::default();
    board.players[0].spells = vec![
        Some(card(100, sys::POS_FACEDOWN_DEFENSE, false)),
        None,
        None,
        None,
        Some(card(101, sys::POS_FACEUP_ATTACK, true)),
    ];
    board.players[1].spells = vec![
        Some(card(101, sys::POS_FACEDOWN_DEFENSE, false)),
        None,
        None,
        None,
        Some(card(100, sys::POS_FACEUP_ATTACK, true)),
    ];

    let d = select_card_decision(&db, &[100], false, 1, 1);
    let st = state(&view_for(&d, &board, None), &db, Recall::FULL);
    let my_field = st["your_field"].as_array().unwrap();
    assert_eq!(my_field[0]["zone"], "Spell & Trap Zone 1");
    assert_eq!(
        my_field[1]["zone"],
        "Spell & Trap Zone 5 (right Pendulum Zone)"
    );

    let opp_field = st["opponent_field"].as_array().unwrap();
    assert_eq!(opp_field[0]["zone"], "Spell & Trap Zone 1");
    assert_eq!(opp_field[0]["name"], "face-down card");
    assert_eq!(opp_field[1]["zone"], "Spell & Trap Zone 5");
}

#[test]
#[ignore = "needs data/cards.cdb and vendor/CardScripts; run with cargo test --release -- --ignored"]
fn real_duel_your_hand_matches_idle_command_options() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let db = CardDb::open(&root.join("data/cards.cdb")).unwrap();
    let scripts = ScriptDir::new(root.join("vendor/CardScripts"));
    let text = std::fs::read_to_string(root.join("tests/fixtures/vanilla.ydk")).unwrap();
    let deck0 = Deck::from_ydk(&text).unwrap();
    let mut deck1 = deck0.clone();
    deck1.main.reverse();
    let known: Vec<CardId> = deck0.main.iter().chain(&deck0.extra).copied().collect();

    let engine = EngineDuel::new(DuelSetup {
        db: &db,
        scripts: &scripts,
        decks: [&deck0, &deck1],
        seed: 1,
    })
    .unwrap();
    let mut session = DuelSession::new(engine, &db, known);
    let mut greedy = GreedyPilot::new(&db);

    let mut checked_players = [false, false];
    for _ in 0..200 {
        match session.next().unwrap() {
            Step::Ended(_) => break,
            Step::Pending(mut pending) => {
                let board = pending.board().unwrap();
                let view = pending.view(&board);
                if view.decision.kind == DecisionKind::IdleCommand {
                    let me = usize::from(view.me);
                    let hand_opts: Vec<_> = view
                        .decision
                        .options
                        .iter()
                        .filter_map(|o| o.card)
                        .filter(|c| c.controller == view.me && c.location == sys::LOCATION_HAND)
                        .collect();
                    if !hand_opts.is_empty() && !checked_players[me] {
                        let st = state(&view, &db, Recall::FULL);
                        let your_hand: Vec<&str> = st["your_hand"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_str().unwrap())
                            .collect();
                        assert_ne!(
                            board.players[0].hand, board.players[1].hand,
                            "hands must differ to detect a swapped player index"
                        );
                        for c in &hand_opts {
                            let seq = c.sequence as usize;
                            let slot = board.players[me].hand[seq].expect("hand slot occupied");
                            assert_eq!(slot.id, c.id, "player {me} hand seq {seq} mismatch");
                            assert_eq!(
                                your_hand[seq],
                                labels::card_name(&db, c.id),
                                "player {me} state.your_hand[{seq}] mismatch"
                            );
                        }
                        checked_players[me] = true;
                        if checked_players == [true, true] {
                            break;
                        }
                    }
                }
                let picks = pending
                    .decision()
                    .forced()
                    .unwrap_or_else(|| greedy.decide(&view).unwrap().picks);
                pending.answer(&picks).unwrap();
            }
        }
    }
    assert_eq!(
        checked_players,
        [true, true],
        "expected IdleCommand with hand options for both players"
    );
}
