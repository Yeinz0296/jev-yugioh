//! The Duel loop. Engine-free tests cover `RetryGuard`; the Duel tests need
//! `data/cards.cdb` and `vendor/CardScripts` (run with `-- --ignored`).

use jev_yugioh::data::cards::CardDb;
use jev_yugioh::data::deck::{Deck, ScriptDir};
use jev_yugioh::duel::{play_duel, DuelOutcome};
use jev_yugioh::engine::DuelSetup;
use jev_yugioh::pilot::{GreedyPilot, RetryGuard};
use std::path::PathBuf;

#[test]
fn retry_guard_aborts_on_third_consecutive_retry() {
    let mut g = RetryGuard::default();
    assert!(g.on_retry().is_ok());
    assert!(g.on_retry().is_ok());
    assert_eq!(g.on_retry(), Err("retry loop".to_string()));
}

#[test]
fn retry_guard_resets_after_accepted_response() {
    let mut g = RetryGuard::default();
    for _ in 0..10 {
        assert!(g.on_retry().is_ok());
        assert!(g.on_retry().is_ok());
        g.on_accepted();
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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
            clock: None,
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
