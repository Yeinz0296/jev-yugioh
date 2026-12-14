//! CLI tests. Pre-Duel tests run offline against a tiny temp-dir environment;
//! engine/live tests need `data/` and `vendor/CardScripts` (run with `-- --ignored`).

use assert_cmd::Command;
use predicates::prelude::*;
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn ygo() -> Command {
    let mut c = Command::cargo_bin("ygo").unwrap();
    c.current_dir(root());
    c
}

struct MiniEnv {
    dir: tempfile::TempDir,
    data: PathBuf,
    scripts: PathBuf,
    good_deck: PathBuf,
    bad_deck: PathBuf,
}

impl MiniEnv {
    fn new() -> Self {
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
        // 14 plain Normal Monsters (type 17) need no Lua scripts and form a banlist-legal 40-card deck.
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
        let good_deck = dir.path().join("good.ydk");
        std::fs::write(&good_deck, ydk).unwrap();

        let bad_deck = dir.path().join("bad.ydk");
        std::fs::write(&bad_deck, "#main\n100\n100\n100\n#extra\n!side\n").unwrap();

        MiniEnv {
            dir,
            data,
            scripts,
            good_deck,
            bad_deck,
        }
    }

    /// Runs `ygo` with `current_dir` inside the temp dir (no repo `.env`) and
    /// `YGO_FAKE_JEV` cleared.
    fn cmd(&self) -> Command {
        let mut c = Command::cargo_bin("ygo").unwrap();
        c.current_dir(self.dir.path());
        c.env_remove("YGO_FAKE_JEV");
        c
    }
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
fn duel_with_illegal_deck_exits_1_and_names_problem() {
    let env = MiniEnv::new();
    let log = env.dir.path().join("x.jsonl");
    env.cmd()
        .args(["duel", "--first"])
        .arg(&env.bad_deck)
        .arg("--second")
        .arg(&env.bad_deck)
        .arg("--data")
        .arg(&env.data)
        .arg("--scripts")
        .arg(&env.scripts)
        .arg("--log")
        .arg(&log)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("main deck has 3 cards"));
    assert!(!log.exists());
}

#[test]
fn duel_with_wrong_scripts_dir_gives_one_clear_error() {
    let env = MiniEnv::new();
    let empty_scripts = env.dir.path().join("empty_scripts");
    std::fs::create_dir_all(&empty_scripts).unwrap();
    let out = env
        .cmd()
        .args(["duel", "--no-banlist", "--first"])
        .arg(&env.good_deck)
        .arg("--second")
        .arg(&env.good_deck)
        .arg("--data")
        .arg(&env.data)
        .arg("--scripts")
        .arg(&empty_scripts)
        .arg("--log")
        .arg(env.dir.path().join("x.jsonl"))
        .assert()
        .code(1)
        .stderr(predicate::str::contains("not a card scripts directory"))
        .get_output()
        .stderr
        .clone();
    assert!(!String::from_utf8(out).unwrap().contains("has no script"));
}

#[test]
fn jev_without_cap_exits_1() {
    let env = MiniEnv::new();
    let log = env.dir.path().join("no_cap.jsonl");
    env.cmd()
        .env_remove("TYPESAFE_API_KEY")
        .args(["duel", "--first"])
        .arg(&env.good_deck)
        .arg("--second")
        .arg(&env.good_deck)
        .arg("--data")
        .arg(&env.data)
        .arg("--scripts")
        .arg(&env.scripts)
        .args(["--pilots", "jev,greedy"])
        .arg("--log")
        .arg(&log)
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "--cap is required when a Jev Pilot plays",
        ));
    assert!(!log.exists());
}

#[test]
fn estimate_over_cap_exits_1_without_network() {
    let env = MiniEnv::new();
    let log = env.dir.path().join("over_cap.jsonl");
    env.cmd()
        .env_remove("TYPESAFE_API_KEY")
        .args(["duel", "--first"])
        .arg(&env.good_deck)
        .arg("--second")
        .arg(&env.good_deck)
        .arg("--data")
        .arg(&env.data)
        .arg("--scripts")
        .arg(&env.scripts)
        .args(["--pilots", "jev,greedy", "--cap", "0.000001"])
        .arg("--log")
        .arg(&log)
        .assert()
        .code(1)
        .stdout(predicate::str::contains("estimate:"))
        .stderr(predicate::str::contains("estimate:"));
    assert!(!log.exists());
}

#[test]
fn missing_key_exits_1() {
    let env = MiniEnv::new();
    let log = env.dir.path().join("missing_key.jsonl");
    env.cmd()
        .env_remove("TYPESAFE_API_KEY")
        .args(["duel", "--first"])
        .arg(&env.good_deck)
        .arg("--second")
        .arg(&env.good_deck)
        .arg("--data")
        .arg(&env.data)
        .arg("--scripts")
        .arg(&env.scripts)
        .args(["--pilots", "jev,greedy", "--cap", "0.10"])
        .arg("--log")
        .arg(&log)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("TYPESAFE_API_KEY"));
    assert!(!log.exists());
}

#[test]
fn estimate_flag_prints_and_exits_0() {
    let env = MiniEnv::new();
    let log = env.dir.path().join("est.jsonl");
    env.cmd()
        .env_remove("TYPESAFE_API_KEY")
        .args(["duel", "--first"])
        .arg(&env.good_deck)
        .arg("--second")
        .arg(&env.good_deck)
        .arg("--data")
        .arg(&env.data)
        .arg("--scripts")
        .arg(&env.scripts)
        .args(["--pilots", "jev,greedy", "--estimate"])
        .arg("--log")
        .arg(&log)
        .assert()
        .success()
        .stdout(predicate::str::contains("estimate: $"));
    assert!(!log.exists());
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
#[ignore = "needs data/cards.cdb and vendor/CardScripts; run with -- --ignored"]
fn fake_jev_cap_reached_aborts_with_exit_2() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("cap.jsonl");
    let fake_path = dir.path().join("fake_jev.jsonl");
    // 1,190,400 tokens costs $0.0499968 (<= $0.05), leaving $0.0000032 (~76 tokens)
    // so the second Jev call's worst-case cost is refused before sending.
    std::fs::write(
        &fake_path,
        "{\"answers\":{\"pick\":{\"type\":\"choice\",\"choice\":\"End turn\",\"probabilities\":{\"End turn\":1.0}}},\"input_tokens\":1190400}\n",
    )
    .unwrap();

    let deck = root().join("tests/fixtures/vanilla.ydk");
    let out = ygo()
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
            "casual",
            "--cap",
            "0.05",
            "--log",
        ])
        .arg(&log)
        .assert()
        .code(2)
        .stdout(predicate::str::contains("estimate: $"))
        .stdout(predicate::str::contains("spent: $"))
        .stdout(predicate::str::contains("spent_usd"))
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).unwrap();
    let spent_line = stdout
        .lines()
        .find(|l| l.starts_with("spent: $"))
        .expect("spent line");
    let spent_val: f64 = spent_line
        .trim_start_matches("spent: $")
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(spent_val <= 0.05, "spent {spent_val} exceeded cap 0.05");

    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines[0]["run"]["pilots"],
        serde_json::json!(["jev", "greedy"])
    );
    assert_eq!(lines[0]["run"]["profile"], "casual");
    assert_eq!(lines[0]["run"]["model"], "jev-1.14.0");
    assert_eq!(lines[0]["run"]["cap_usd"], 0.05);

    let last = lines.last().unwrap();
    let reason = last["duel_end"]["outcome"]["Aborted"]["reason"]
        .as_str()
        .expect("Aborted reason");
    assert!(reason.contains("spend cap"), "{reason}");
    assert!(last["duel_end"].get("spent_usd").is_none());
}

#[test]
#[ignore = "live API call; costs money and needs TYPESAFE_API_KEY"]
fn live_jev_vs_greedy_vanilla() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("live.jsonl");
    let deck = root().join("tests/fixtures/vanilla.ydk");
    let output = ygo()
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
            "casual",
            "--cap",
            "0.05",
            "--log",
        ])
        .arg(&log)
        .output()
        .unwrap();
    let code = output.status.code().unwrap_or(-1);
    assert!(code == 0 || code == 2, "unexpected exit code {code}");

    let stdout = String::from_utf8(output.stdout).unwrap();
    let spent_line = stdout
        .lines()
        .find(|l| l.starts_with("spent: $"))
        .expect("spent line");
    let spent_val: f64 = spent_line
        .trim_start_matches("spent: $")
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(spent_val <= 0.05, "spent {spent_val} exceeded cap 0.05");

    let text = std::fs::read_to_string(&log).unwrap();
    for line in text.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        if v.get("pilot").and_then(Value::as_str) == Some("jev")
            && v.get("forced") != Some(&Value::Bool(true))
        {
            assert!(v.get("note").is_some(), "missing note on Jev line: {line}");
        }
    }
}
