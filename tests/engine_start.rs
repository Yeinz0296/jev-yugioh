use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::data::deck::{Deck, ScriptDir};
use jev_yugioh::engine::{split_messages, DuelSetup, EngineDuel};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

fn record(kind: u8, rest: &[u8]) -> Vec<u8> {
    let mut out = ((rest.len() + 1) as u32).to_le_bytes().to_vec();
    out.push(kind);
    out.extend_from_slice(rest);
    out
}

#[test]
fn split_messages_reads_length_prefixed_records() {
    let mut buf = record(11, &[1, 2, 3]);
    buf.extend(record(90, &[]));
    let msgs = split_messages(&buf).unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].kind, 11);
    assert_eq!(msgs[0].body, vec![1, 2, 3]);
    assert_eq!(msgs[1].kind, 90);
    assert!(msgs[1].body.is_empty());
    assert!(split_messages(&[]).unwrap().is_empty());
}

#[test]
fn split_messages_rejects_truncated_buffer() {
    let buf = record(11, &[1, 2, 3]);
    assert!(split_messages(&buf[..buf.len() - 1]).is_err());
    assert!(split_messages(&buf[..2]).is_err());
    // A zero-length record has no message id.
    assert!(split_messages(&0u32.to_le_bytes()).is_err());
}

// 100 Normal Monster, 101 Effect Monster.
fn mini_db(dir: &Path) -> CardDb {
    let path = dir.join("mini.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);
         INSERT INTO datas VALUES (100, 3, 0, 0, 17, 1000, 1000, 4, 1, 1, 0);
         INSERT INTO datas VALUES (101, 3, 0, 0, 33, 1000, 1000, 4, 1, 1, 0);",
    )
    .unwrap();
    CardDb::open(&path).unwrap()
}

fn setup<'a>(db: &'a CardDb, scripts: &'a ScriptDir, deck: &'a Deck) -> DuelSetup<'a> {
    DuelSetup {
        db,
        scripts,
        decks: [deck, deck],
        seed: 7,
        clock: None,
    }
}

#[test]
fn deck_with_unscripted_card_fails_before_engine() {
    let dir = tempfile::tempdir().unwrap();
    let db = mini_db(dir.path());
    let scripts = ScriptDir::new(dir.path().join("scripts"));
    let deck = Deck {
        main: vec![CardId(100), CardId(101), CardId(999)],
        extra: vec![],
        side: vec![],
    };
    let err = EngineDuel::new(setup(&db, &scripts, &deck))
        .err()
        .expect("must fail")
        .to_string();
    assert!(err.contains("NoScript(CardId(101))"), "{err}");
    assert!(err.contains("UnknownCard(CardId(999))"), "{err}");
    assert!(!err.contains("constant.lua"), "{err}");
}

#[test]
fn missing_constant_lua_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let db = mini_db(dir.path());
    let scripts = ScriptDir::new(dir.path().join("scripts"));
    let deck = Deck {
        main: vec![CardId(100); 40],
        extra: vec![],
        side: vec![],
    };
    let err = EngineDuel::new(setup(&db, &scripts, &deck))
        .err()
        .expect("must fail")
        .to_string();
    assert!(err.contains("constant.lua"), "{err}");
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
#[ignore = "needs data/cards.cdb and vendor/CardScripts; run with cargo test --release -- --ignored"]
fn vanilla_duel_reaches_first_decision() {
    let db = CardDb::open(&root().join("data/cards.cdb")).unwrap();
    let scripts = ScriptDir::new(root().join("vendor/CardScripts"));
    let text = std::fs::read_to_string(root().join("tests/fixtures/vanilla.ydk")).unwrap();
    let deck = Deck::from_ydk(&text).unwrap();
    assert_eq!(deck.main.len(), 40);

    let mut duel = EngineDuel::new(setup(&db, &scripts, &deck)).unwrap();
    let msgs = duel.process().unwrap();
    let kinds: Vec<u8> = msgs.iter().map(|m| m.kind).collect();
    eprintln!("message kinds before first decision: {kinds:?}");
    let last = *kinds.last().expect("engine produced messages");
    let decisions = [
        ocg_sys::MSG_SELECT_IDLECMD,
        ocg_sys::MSG_SELECT_CHAIN,
        ocg_sys::MSG_SELECT_EFFECTYN,
    ];
    assert!(
        decisions.contains(&(last as u32)),
        "last message {last}, all {kinds:?}"
    );
    assert!(!duel.is_ended());
    assert!(duel.logs().is_empty(), "engine errors: {:?}", duel.logs());
}
