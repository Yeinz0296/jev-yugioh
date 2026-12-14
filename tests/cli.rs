//! CLI tests. The illegal-deck test needs only `data/cards.cdb` for the check;
//! the mirror test needs `data/` and `vendor/CardScripts` (run with `-- --ignored`).

use assert_cmd::Command;
use predicates::prelude::*;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn ygo() -> Command {
    let mut c = Command::cargo_bin("ygo").unwrap();
    c.current_dir(root());
    c
}

#[test]
#[ignore = "needs data/cards.cdb, data/lflist and vendor/CardScripts; run with -- --ignored"]
fn duel_with_illegal_deck_exits_1_and_names_problem() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.ydk");
    // 3 cards: far below the 40-card minimum.
    std::fs::write(&bad, "#main\n89631139\n89631139\n89631139\n#extra\n!side\n").unwrap();
    ygo()
        .args(["duel", "--first"])
        .arg(&bad)
        .arg("--second")
        .arg(&bad)
        .arg("--log")
        .arg(dir.path().join("x.jsonl"))
        .assert()
        .code(1)
        .stderr(predicate::str::contains("main deck has 3 cards"));
}

#[test]
#[ignore = "needs data/cards.cdb, data/lflist and vendor/CardScripts; run with -- --ignored"]
fn duel_vanilla_mirror_exits_0() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("run.jsonl");
    let deck = root().join("tests/fixtures/vanilla.ydk");
    ygo()
        .args(["duel", "--no-banlist", "--first"])
        .arg(&deck)
        .arg("--second")
        .arg(&deck)
        .args(["--seed", "1", "--log"])
        .arg(&log)
        .assert()
        .success()
        .stdout(predicate::str::contains("turns"));
    let text = std::fs::read_to_string(&log).unwrap();
    let first = text.lines().next().unwrap();
    assert!(first.starts_with("{\"run\":"), "{first}");
    assert!(text.lines().nth(1).unwrap().contains("duel_start"));
    assert!(text.lines().last().unwrap().contains("duel_end"));
}

#[test]
fn missing_deck_file_exits_1() {
    ygo()
        .args([
            "duel",
            "--first",
            "/nonexistent/a.ydk",
            "--second",
            "/nonexistent/b.ydk",
        ])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("a.ydk"));
}

#[test]
#[ignore = "needs data/cards.cdb and vendor/CardScripts; run with -- --ignored"]
fn duel_timeout_aborts_with_exit_2_and_one_duel_end() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("run.jsonl");
    let deck = root().join("tests/fixtures/vanilla.ydk");
    ygo()
        .args(["duel", "--no-banlist", "--timeout", "0", "--first"])
        .arg(&deck)
        .arg("--second")
        .arg(&deck)
        .arg("--log")
        .arg(&log)
        .assert()
        .code(2)
        .stdout(predicate::str::contains("engine timeout"));
    let text = std::fs::read_to_string(&log).unwrap();
    let ends: Vec<&str> = text.lines().filter(|l| l.contains("duel_end")).collect();
    assert_eq!(ends.len(), 1, "{text}");
    assert!(ends[0].contains("\"Aborted\"") && ends[0].contains("engine timeout"));
    assert!(text.lines().last().unwrap().contains("duel_end"));
}

#[test]
#[ignore = "needs data/cards.cdb; run with -- --ignored"]
fn duel_with_wrong_scripts_dir_gives_one_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let deck = root().join("tests/fixtures/vanilla.ydk");
    let out = ygo()
        .args(["duel", "--no-banlist", "--first"])
        .arg(&deck)
        .arg("--second")
        .arg(&deck)
        .arg("--scripts")
        .arg(dir.path())
        .arg("--log")
        .arg(dir.path().join("x.jsonl"))
        .assert()
        .code(1)
        .stderr(predicate::str::contains("not a card scripts directory"))
        .get_output()
        .stderr
        .clone();
    assert!(!String::from_utf8(out).unwrap().contains("has no script"));
}
