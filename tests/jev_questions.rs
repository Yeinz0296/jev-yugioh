use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::data::deck::{Deck, ScriptDir};
use jev_yugioh::duel::{DuelSession, Step};
use jev_yugioh::engine::board::{Board, CardState, Side};
use jev_yugioh::engine::decision::{Decision, DecisionKind};
use jev_yugioh::engine::labels;
use jev_yugioh::engine::{DuelSetup, EngineDuel, RawMessage};
use jev_yugioh::jev::questions::{
    choice_probs, final_request, noul_probs, plan, state, Plan, Recall, DO_NOTHING_KEY,
    MAX_QUESTIONS_PER_REQUEST,
};
use jev_yugioh::jev::{worst_case_tokens, JevRequest, JevResponse};
use jev_yugioh::pilot::{DecisionView, GreedyPilot, Pilot};
use ocg_sys as sys;
use rusqlite::Connection;
use serde_json::{json, Map};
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
}

#[test]
fn one_plan_uses_labels_in_given_order() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 1);
    let order = [2, 0, 1];
    let Plan::One(req) = plan(&view_for(&d, &board, None), &db, Recall::FULL, &order) else {
        panic!("expected Plan::One");
    };
    let criteria = req.questions["pick"]["criteria"].as_object().unwrap();
    let keys: Vec<&str> = criteria.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            d.options[2].label.as_str(),
            d.options[0].label.as_str(),
            d.options[1].label.as_str(),
        ]
    );
}

#[test]
fn optional_pick_adds_do_nothing() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101], true, 0, 1);
    let Plan::One(req) = plan(&view_for(&d, &board, None), &db, Recall::FULL, &[1, 0]) else {
        panic!("expected Plan::One");
    };
    let criteria = req.questions["pick"]["criteria"].as_object().unwrap();
    let keys: Vec<&str> = criteria.keys().map(String::as_str).collect();
    assert_eq!(keys.last().copied(), Some(DO_NOTHING_KEY));
    assert_eq!(keys.len(), 3);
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

    let Plan::Chunked { first, chunks } =
        plan(&view_for(&d, &board, None), &db, Recall::FULL, &order)
    else {
        panic!("expected Plan::Chunked");
    };
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].len(), 255);
    assert_eq!(chunks[1].len(), 45);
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

    let second = final_request(&view_for(&d, &board, None), &db, Recall::FULL, &[0, 255]);
    assert_eq!(second.questions.len(), 1);
    assert_eq!(
        second.questions["pick"]["criteria"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn multi_pick_is_one_noul_per_option() {
    let (_dir, db) = make_db(&[(100, "Alpha", ""), (101, "Beta", ""), (102, "Gamma", "")]);
    let board = Board::default();
    let d = select_card_decision(&db, &[100, 101, 102], false, 1, 2);
    let Plan::Many(req) = plan(
        &view_for(&d, &board, Some("Select cards")),
        &db,
        Recall::FULL,
        &[2, 0, 1],
    ) else {
        panic!("expected Plan::Many");
    };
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
    let cards: Vec<(u32, String, String)> = (1..=40)
        .map(|i| (2000 + i, format!("Monster Card {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();

    let ids20: Vec<u32> = (1..=20).map(|i| 2000 + i).collect();
    let d20 = select_card_decision(&db, &ids20, false, 1, 2);
    let order20: Vec<usize> = (0..20).rev().collect();
    let Plan::Many(req20) = plan(&view_for(&d20, &board, None), &db, Recall::FULL, &order20) else {
        panic!("expected Plan::Many for 20 options");
    };

    let ids40: Vec<u32> = (1..=40).map(|i| 2000 + i).collect();
    let d40 = select_card_decision(&db, &ids40, false, 1, 2);
    let order40: Vec<usize> = (0..40).rev().collect();
    let Plan::Many(req40) = plan(&view_for(&d40, &board, None), &db, Recall::FULL, &order40) else {
        panic!("expected Plan::Many for 40 options");
    };

    let bytes20 = serde_json::to_vec(&req20).unwrap().len() as f64;
    let bytes40 = serde_json::to_vec(&req40).unwrap().len() as f64;
    assert!(
        bytes40 < 2.3 * bytes20,
        "Plan::Many should grow linearly: 20 opts={bytes20} B, 40 opts={bytes40} B (ratio={:.2}x)",
        bytes40 / bytes20
    );
}

#[test]
fn multi_select_over_64_options_is_skipped() {
    let cards: Vec<(u32, String, String)> = (1..=80)
        .map(|i| (3000 + i, format!("Option {i:02}"), String::new()))
        .collect();
    let refs: Vec<(u32, &str, &str)> = cards
        .iter()
        .map(|(id, n, d)| (*id, n.as_str(), d.as_str()))
        .collect();
    let (_dir, db) = make_db(&refs);
    let board = Board::default();

    // Exactly 64 options is at the question limit and still fits.
    let ids64: Vec<u32> = (1..=64).map(|i| 3000 + i).collect();
    let d64 = select_card_decision(&db, &ids64, false, 1, 2);
    let order64: Vec<usize> = (0..64).collect();
    let Plan::Many(req64) = plan(&view_for(&d64, &board, None), &db, Recall::FULL, &order64) else {
        panic!("expected Plan::Many for 64 options");
    };
    assert_eq!(MAX_QUESTIONS_PER_REQUEST, 64);
    assert_eq!(req64.questions.len(), MAX_QUESTIONS_PER_REQUEST);

    // 65 and 80 options exceed MAX_QUESTIONS_PER_REQUEST (64) -> Plan::Skip.
    for count in [65usize, 80] {
        let ids: Vec<u32> = (1..=count as u32).map(|i| 3000 + i).collect();
        let d = select_card_decision(&db, &ids, false, 1, 2);
        let order: Vec<usize> = (0..count).collect();
        let planned = plan(&view_for(&d, &board, None), &db, Recall::FULL, &order);
        assert!(
            matches!(planned, Plan::Skip),
            "expected Plan::Skip for {count} multi-select options, got {planned:?}"
        );
    }
}

#[test]
fn fits_limits_uses_calibrated_per_question_token_bound() {
    let (_dir, db) = make_db(&[(100, "Very Long Archetype Card Name", "Short text")]);
    let d = select_card_decision(&db, &[100, 100], false, 1, 1);

    // ~2,200 cards in hand (~70 KB): under bytes/3 (~23k <= 30k) it would slip past
    // QUESTION_TOKEN_LIMIT, but under the calibrated worst_case_tokens (~35k > 30k)
    // it must be rejected (and since hand is non-memory, it falls back to Plan::Skip).
    let mut big_hand_board = Board::default();
    big_hand_board.players[0].hand = vec![Some(card(100, 0, false)); 2_200];
    let st = state(&view_for(&d, &big_hand_board, None), &db, Recall::FULL);
    let state_bytes = serde_json::to_vec(&st).unwrap().len() as u64;
    assert!(
        state_bytes.div_ceil(3) < 30_000 && state_bytes.div_ceil(2) > 30_000,
        "test setup should sit between bytes/3 and bytes/2 of 30k (state_bytes={state_bytes})"
    );
    assert!(matches!(
        plan(
            &view_for(&d, &big_hand_board, None),
            &db,
            Recall::FULL,
            &[0, 1]
        ),
        Plan::Skip
    ));
}

#[test]
fn size_guard_drops_memory_then_skips_when_oversized() {
    let (_dir, db) = make_db(&[(100, "Very Long Archetype Card Name", "Short text")]);
    let d = select_card_decision(&db, &[100, 100], false, 1, 1);

    // 1. Huge graveyard pushes single question + state past 30,000 tokens;
    //    dropping memory sections makes it fit.
    let mut big_grave_board = Board::default();
    big_grave_board.players[0].grave = vec![Some(card(100, 0, true)); 4_000];
    let Plan::One(req) = plan(
        &view_for(&d, &big_grave_board, None),
        &db,
        Recall::FULL,
        &[0, 1],
    ) else {
        panic!("expected Plan::One after dropping memory sections");
    };
    assert!(req.state.get("your_graveyard").is_none());
    assert!(req.state.get("opponent_graveyard").is_none());
    assert!(req.state.get("banished").is_none());
    assert!(req.state.get("your_deck").is_none());
    assert!(worst_case_tokens(&req) <= 30_000);

    // 2. Huge hand (non-memory) still exceeds 30,000 tokens without memory -> Plan::Skip.
    let mut big_hand_board = Board::default();
    big_hand_board.players[0].hand = vec![Some(card(100, 0, false)); 4_000];
    assert!(matches!(
        plan(
            &view_for(&d, &big_hand_board, None),
            &db,
            Recall::FULL,
            &[0, 1]
        ),
        Plan::Skip
    ));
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

    assert!(matches!(
        plan(
            &view_for(&sort_card, &board, None),
            &db,
            Recall::FULL,
            &[0, 1]
        ),
        Plan::Skip
    ));
    assert!(matches!(
        plan(
            &view_for(&sort_chain, &board, None),
            &db,
            Recall::FULL,
            &[0, 1]
        ),
        Plan::Skip
    ));
    assert!(matches!(
        plan(&view_for(&rps, &board, None), &db, Recall::FULL, &[0, 1, 2]),
        Plan::Skip
    ));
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
        let check_req = |req: &JevRequest| {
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
        };
        match plan(&v, &db, Recall::FULL, &order) {
            Plan::One(req) | Plan::Many(req) => check_req(&req),
            Plan::Chunked { first, .. } => check_req(&first),
            Plan::Skip => {}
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
