use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::duel::{DuelOutcome, DuelSession, SessionError, Step};
use jev_yugioh::engine::board::{Board, CardState};
use jev_yugioh::engine::decision::DecisionKind;
use jev_yugioh::engine::scripted::{ScriptedEngine, ScriptedStep};
use jev_yugioh::engine::threaded::ThreadedEngine;
use jev_yugioh::engine::{DuelEngine, EngineError, RawMessage};
use ocg_sys as sys;
use rusqlite::Connection;
use std::path::PathBuf;
use std::time::Duration;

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
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/decisions")
        .join(name);
    let bytes = std::fs::read(&path).unwrap();
    RawMessage {
        kind: bytes[0],
        body: bytes[1..].to_vec(),
    }
}

fn msg(kind: u32, body: Vec<u8>) -> RawMessage {
    RawMessage {
        kind: kind as u8,
        body,
    }
}

fn lp_msg(kind: u32, player: u8, amount: u32) -> RawMessage {
    let mut body = vec![player];
    body.extend_from_slice(&amount.to_le_bytes());
    msg(kind, body)
}

#[test]
fn tracks_turn_phase_and_life_points() {
    let (_dir, db) = empty_db();
    let batch = vec![
        msg(sys::MSG_NEW_TURN, vec![0]),
        msg(sys::MSG_NEW_PHASE, 0x0004u16.to_le_bytes().to_vec()),
        lp_msg(sys::MSG_DAMAGE, 0, 1200),
        lp_msg(sys::MSG_PAY_LPCOST, 0, 500),
        lp_msg(sys::MSG_RECOVER, 0, 300),
        lp_msg(sys::MSG_LPUPDATE, 1, 4500),
        fixture("select_idlecmd_25036.bin"),
    ];
    let engine = ScriptedEngine::from_batches(vec![batch]);
    let mut session = DuelSession::new(engine, &db, vec![]);

    let Step::Pending(pending) = session.next().unwrap() else {
        panic!("expected Pending");
    };
    assert_eq!(pending.turn(), 1);
    assert_eq!(pending.phase(), 0x0004);
    assert_eq!(pending.life_points(), [6600, 4500]);
    assert!(!pending.is_retry());
    let board = Board::default();
    let view = pending.view(&board);
    assert_eq!(view.turn, 1);
    assert_eq!(view.phase, 0x0004);
    assert_eq!(view.life_points, [6600, 4500]);
    assert_eq!(view.me, pending.decision().player);
    assert_eq!(view.board, &board);
    assert!(view.prompt.is_none());
}

#[test]
fn msg_win_ends_duel_even_with_other_messages() {
    let (_dir, db) = empty_db();
    let batch = vec![
        msg(sys::MSG_NEW_TURN, vec![0]),
        msg(sys::MSG_WIN, vec![0, 1]),
        fixture("select_idlecmd_25036.bin"),
    ];
    let mut session = DuelSession::new(ScriptedEngine::from_batches(vec![batch]), &db, vec![]);
    let Step::Ended(outcome) = session.next().unwrap() else {
        panic!("expected Ended");
    };
    assert_eq!(
        outcome,
        DuelOutcome::Win {
            winner: 0,
            reason: 1
        }
    );
    assert_eq!(session.turn(), 1);

    let draw_batch = vec![msg(sys::MSG_WIN, vec![2, 0])];
    let mut draw_session =
        DuelSession::new(ScriptedEngine::from_batches(vec![draw_batch]), &db, vec![]);
    let Step::Ended(draw_outcome) = draw_session.next().unwrap() else {
        panic!("expected Ended");
    };
    assert_eq!(draw_outcome, DuelOutcome::Draw);
}

#[test]
fn keeps_last_decision_in_batch() {
    let (_dir, db) = empty_db();
    let batch = vec![
        fixture("select_idlecmd_25036.bin"),
        fixture("select_yesno_34045.bin"),
    ];
    let mut session = DuelSession::new(ScriptedEngine::from_batches(vec![batch]), &db, vec![]);
    let Step::Pending(pending) = session.next().unwrap() else {
        panic!("expected Pending");
    };
    assert_eq!(pending.decision().kind, DecisionKind::YesNo);
}

#[test]
fn msg_retry_reasks_then_aborts_on_limit() {
    let (_dir, db) = empty_db();
    let first = fixture("select_yesno_34045.bin");
    let second = fixture("select_idlecmd_25036.bin");
    let retry = || vec![msg(sys::MSG_RETRY, vec![])];

    let engine = ScriptedEngine::from_batches(vec![
        vec![first.clone()],
        retry(),              // retry 1 -> reask
        retry(),              // retry 2 -> reask
        vec![second.clone()], // accepted -> resets counter
        retry(),              // retry 1 -> reask
        retry(),              // retry 2 -> reask
        retry(),              // retry 3 -> abort
    ]);
    let mut session = DuelSession::new(engine, &db, vec![]);

    let d1 = {
        let Step::Pending(p) = session.next().unwrap() else {
            panic!("expected Pending");
        };
        assert!(!p.is_retry());
        let d = p.decision().clone();
        p.answer(&[0]).unwrap();
        d
    };
    for _ in 0..2 {
        let Step::Pending(p) = session.next().unwrap() else {
            panic!("expected retry Pending");
        };
        assert!(p.is_retry());
        assert_eq!(p.decision(), &d1);
        p.answer(&[0]).unwrap();
    }

    let d2 = {
        let Step::Pending(p) = session.next().unwrap() else {
            panic!("expected accepted second Pending");
        };
        assert!(!p.is_retry());
        let d = p.decision().clone();
        p.answer(&[0]).unwrap();
        d
    };
    for _ in 0..2 {
        let Step::Pending(p) = session.next().unwrap() else {
            panic!("expected retry Pending after reset");
        };
        assert!(p.is_retry());
        assert_eq!(p.decision(), &d2);
        p.answer(&[0]).unwrap();
    }
    let Step::Ended(outcome) = session.next().unwrap() else {
        panic!("expected retry loop abort");
    };
    assert_eq!(
        outcome,
        DuelOutcome::Aborted {
            reason: "retry loop".into()
        }
    );

    // with_max_retries(1) aborts on the first retry.
    let engine = ScriptedEngine::from_batches(vec![vec![first], retry()]);
    let mut session = DuelSession::new(engine, &db, vec![]).with_max_retries(1);
    {
        let Step::Pending(p) = session.next().unwrap() else {
            panic!("expected Pending");
        };
        p.answer(&[0]).unwrap();
    }
    let Step::Ended(outcome) = session.next().unwrap() else {
        panic!("expected immediate retry abort");
    };
    assert_eq!(
        outcome,
        DuelOutcome::Aborted {
            reason: "retry loop".into()
        }
    );
}

#[test]
fn dropping_pending_without_answer_errors_on_next() {
    let (_dir, db) = empty_db();
    let engine = ScriptedEngine::from_batches(vec![
        vec![fixture("select_yesno_34045.bin")],
        vec![fixture("select_idlecmd_25036.bin")],
    ]);
    let mut session = DuelSession::new(engine, &db, vec![]);
    {
        let Step::Pending(_pending) = session.next().unwrap() else {
            panic!("expected Pending");
        };
    }
    assert!(matches!(
        session.next(),
        Err(SessionError::UnansweredDecision)
    ));
}

#[test]
fn answer_encodes_and_sends_response() {
    let (_dir, db) = empty_db();
    let engine = ScriptedEngine::from_batches(vec![vec![fixture("select_yesno_34045.bin")]]);
    let responses = engine.responses();
    let mut session = DuelSession::new(engine, &db, vec![]);

    let Step::Pending(pending) = session.next().unwrap() else {
        panic!("expected Pending");
    };
    let expected = pending.decision().encode(&[0]).unwrap();
    pending.answer(&[0]).unwrap();

    let sent = responses.lock().unwrap();
    assert_eq!(sent.as_slice(), &[expected]);
}

#[test]
fn threaded_engine_ignores_idle_time_and_times_out_slow_process() {
    let mut engine = ThreadedEngine::spawn(Duration::from_millis(80), || {
        Ok(ScriptedEngine::new(vec![
            ScriptedStep::ok(vec![msg(sys::MSG_NEW_TURN, vec![0])]),
            ScriptedStep::ok(vec![msg(sys::MSG_NEW_TURN, vec![1])]),
            ScriptedStep::ok(vec![msg(sys::MSG_WIN, vec![0, 1])])
                .with_delay(Duration::from_millis(250)),
        ]))
    })
    .unwrap();

    let first = engine.process().unwrap();
    assert_eq!(first.len(), 1);
    // Sleep longer than the per-call timeout on the caller thread: idle time is ignored.
    std::thread::sleep(Duration::from_millis(160));
    let second = engine.process().unwrap();
    assert_eq!(second.len(), 1);

    // Slow engine call times out.
    assert!(matches!(engine.process(), Err(EngineError::Timeout)));

    // Startup timeout is also enforced.
    let slow_start = ThreadedEngine::spawn(Duration::from_millis(50), || {
        std::thread::sleep(Duration::from_millis(200));
        Ok(ScriptedEngine::new(vec![]))
    });
    assert!(matches!(slow_start, Err(EngineError::Timeout)));
}

#[test]
fn pending_board_reads_through_engine_and_threaded_adapter() {
    let (_dir, db) = empty_db();
    let mut expected = Board::default();
    expected.players[0].hand.push(Some(CardState {
        id: CardId(89631139),
        position: 0,
        attack: 3000,
        defense: 2500,
        materials: 0,
        public: false,
    }));

    let board_for_worker = expected.clone();
    let engine = ThreadedEngine::spawn(Duration::from_millis(200), move || {
        Ok(
            ScriptedEngine::from_batches(vec![vec![fixture("select_yesno_34045.bin")]])
                .with_board(board_for_worker),
        )
    })
    .unwrap();
    let mut session = DuelSession::new(engine, &db, vec![]);

    let Step::Pending(mut pending) = session.next().unwrap() else {
        panic!("expected Pending");
    };
    let got = pending.board().unwrap();
    assert_eq!(got, expected);
    assert_eq!(pending.view(&got).board, &expected);
}

#[test]
fn msg_hint_sets_and_clears_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let cdb = dir.path().join("cards.cdb");
    let c = Connection::open(&cdb).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);
         INSERT INTO datas VALUES (75500286, 3, 0, 0, 2, 0, 0, 0, 0, 0, 0);
         INSERT INTO texts VALUES (75500286, 'Gold Sarcophagus', 'banish 1 card');",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("strings.conf"),
        "!system 500 Select the card(s) to Tribute\n",
    )
    .unwrap();
    let db = CardDb::open_dir(dir.path()).unwrap();

    let hint = |data: u64| {
        let mut body = vec![3u8 /* HINT_SELECTMSG */, 0u8 /* player 0 */];
        body.extend_from_slice(&data.to_le_bytes());
        msg(sys::MSG_HINT, body)
    };
    let mut yesno_p0 = vec![0u8 /* player 0 */];
    yesno_p0.extend_from_slice(&500u64.to_le_bytes());

    let engine = ScriptedEngine::from_batches(vec![
        vec![hint(500), msg(sys::MSG_SELECT_YESNO, yesno_p0.clone())],
        vec![msg(sys::MSG_SELECT_YESNO, yesno_p0.clone())],
        // SelectPlace passes a raw card code in HINT_SELECTMSG.
        vec![hint(75500286), msg(sys::MSG_SELECT_YESNO, yesno_p0.clone())],
        // data == 0 clears a pending hint.
        vec![hint(500), hint(0), msg(sys::MSG_SELECT_YESNO, yesno_p0)],
    ]);
    let mut session = DuelSession::new(engine, &db, vec![]);
    let board = Board::default();

    {
        let Step::Pending(pending) = session.next().unwrap() else {
            panic!("expected Pending");
        };
        assert_eq!(pending.prompt(), Some("Select the card(s) to Tribute"));
        assert_eq!(
            pending.view(&board).prompt,
            Some("Select the card(s) to Tribute")
        );
        pending.answer(&[0]).unwrap();
    }
    {
        let Step::Pending(pending) = session.next().unwrap() else {
            panic!("expected second Pending");
        };
        assert_eq!(pending.prompt(), None);
        assert_eq!(pending.view(&board).prompt, None);
        pending.answer(&[0]).unwrap();
    }
    {
        let Step::Pending(pending) = session.next().unwrap() else {
            panic!("expected third Pending");
        };
        assert_eq!(pending.prompt(), Some("Select a zone for Gold Sarcophagus"));
        pending.answer(&[0]).unwrap();
    }
    {
        let Step::Pending(pending) = session.next().unwrap() else {
            panic!("expected fourth Pending");
        };
        assert_eq!(pending.prompt(), None);
    }
}
