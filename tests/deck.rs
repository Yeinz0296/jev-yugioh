use jev_yugioh::data::banlist::Banlist;
use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::data::deck::{Deck, DeckProblem, ScriptDir};
use rusqlite::Connection;
use std::path::PathBuf;

// 100 Normal monster, 101 effect monster, 102 alias of 101, 103 effect monster (forbidden),
// 104 alt art of 101 (alias+3), 105 far alias of 101, 200 fusion monster, 400 normal pendulum monster.
fn make_db(dir: &tempfile::TempDir) -> PathBuf {
    let path = dir.path().join("mini.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text,
            str1 text, str2 text, str3 text, str4 text, str5 text, str6 text, str7 text, str8 text,
            str9 text, str10 text, str11 text, str12 text, str13 text, str14 text, str15 text, str16 text);
         INSERT INTO datas VALUES (100, 3, 0, 0, 17, 1000, 1000, 4, 1, 1, 0);
         INSERT INTO datas VALUES (101, 3, 0, 0, 33, 1000, 1000, 4, 1, 1, 0);
         INSERT INTO datas VALUES (102, 3, 101, 0, 33, 1000, 1000, 4, 1, 1, 0);
         INSERT INTO datas VALUES (103, 3, 0, 0, 33, 1000, 1000, 4, 1, 1, 0);
         INSERT INTO datas VALUES (104, 3, 101, 0, 33, 1000, 1000, 4, 1, 1, 0);
         INSERT INTO datas VALUES (150, 3, 101, 0, 33, 1000, 1000, 4, 1, 1, 0);
         INSERT INTO datas VALUES (200, 3, 0, 0, 65, 2500, 2000, 6, 1, 1, 0);
         INSERT INTO datas VALUES (400, 3, 0, 0, 16777233, 1000, 1000, 4, 1, 1, 0);",
    )
    .unwrap();
    path
}

struct Env {
    _dir: tempfile::TempDir,
    db: CardDb,
    scripts: ScriptDir,
    banlist: Banlist,
}

fn env(script_ids: &[u32]) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let db = CardDb::open(&make_db(&dir)).unwrap();
    let root = dir.path().join("scripts");
    std::fs::create_dir_all(root.join("official")).unwrap();
    for id in script_ids {
        std::fs::write(
            root.join("official").join(format!("c{id}.lua")),
            b"-- script",
        )
        .unwrap();
    }
    std::fs::write(root.join("constant.lua"), b"-- constants").unwrap();
    let banlist = Banlist::parse("!test\n103 0\n").unwrap();
    Env {
        _dir: dir,
        db,
        scripts: ScriptDir::new(root),
        banlist,
    }
}

fn ids(v: &[u32]) -> Vec<CardId> {
    v.iter().map(|&i| CardId(i)).collect()
}

#[test]
fn ydk_round_trip() {
    let text = "#created by tester\n#main\n101\n101\n100\n\n#extra\n200\n!side\n103\n";
    let deck = Deck::from_ydk(text).unwrap();
    assert_eq!(deck.main, ids(&[101, 101, 100]));
    assert_eq!(deck.extra, ids(&[200]));
    assert_eq!(deck.side, ids(&[103]));
    let again = Deck::from_ydk(&deck.to_ydk()).unwrap();
    assert_eq!(again, deck);
}

#[test]
fn ydk_rejects_garbage() {
    assert!(Deck::from_ydk("#main\nabc\n").is_err());
    assert!(Deck::from_ydk("101\n").is_err());
}

#[test]
fn rejects_unknown_id() {
    let e = env(&[101]);
    let deck = Deck {
        main: ids(&[999]),
        extra: vec![],
        side: vec![],
    };
    let problems = deck.check(&e.db, &e.banlist, &e.scripts);
    assert!(problems.contains(&DeckProblem::UnknownCard(CardId(999))));
}

#[test]
fn counts_alias_as_same_card() {
    let e = env(&[101, 102]);
    let deck = Deck {
        main: ids(&[101, 101, 102, 102]),
        extra: vec![],
        side: vec![],
    };
    let problems = deck.check(&e.db, &e.banlist, &e.scripts);
    assert!(problems.contains(&DeckProblem::TooManyCopies {
        id: CardId(101),
        count: 4,
        limit: 3
    }));
}

#[test]
fn extra_deck_monster_in_main_is_wrong_section() {
    let e = env(&[200]);
    let deck = Deck {
        main: ids(&[200]),
        extra: vec![],
        side: vec![],
    };
    assert!(deck
        .check(&e.db, &e.banlist, &e.scripts)
        .contains(&DeckProblem::WrongSection(CardId(200))));
    let deck = Deck {
        main: vec![],
        extra: ids(&[101]),
        side: vec![],
    };
    let e = env(&[101]);
    assert!(deck
        .check(&e.db, &e.banlist, &e.scripts)
        .contains(&DeckProblem::WrongSection(CardId(101))));
}

#[test]
fn main_size_39_and_61_rejected() {
    let e = env(&[101]);
    for n in [39usize, 61] {
        let deck = Deck {
            main: vec![CardId(101); n],
            extra: vec![],
            side: vec![],
        };
        let problems = deck.check(&e.db, &e.banlist, &e.scripts);
        assert!(problems.contains(&DeckProblem::MainSize(n)), "{n}");
    }
    let deck = Deck {
        main: vec![CardId(101); 40],
        extra: vec![],
        side: vec![],
    };
    let problems = deck.check(&e.db, &e.banlist, &e.scripts);
    assert!(!problems
        .iter()
        .any(|p| matches!(p, DeckProblem::MainSize(_))));
}

#[test]
fn extra_size_16_rejected() {
    let e = env(&[200]);
    let deck = Deck {
        main: vec![],
        extra: vec![CardId(200); 16],
        side: vec![],
    };
    assert!(deck
        .check(&e.db, &e.banlist, &e.scripts)
        .contains(&DeckProblem::ExtraSize(16)));
}

#[test]
fn forbidden_card_rejected() {
    let e = env(&[103]);
    let deck = Deck {
        main: ids(&[103]),
        extra: vec![],
        side: vec![],
    };
    assert!(deck
        .check(&e.db, &e.banlist, &e.scripts)
        .contains(&DeckProblem::TooManyCopies {
            id: CardId(103),
            count: 1,
            limit: 0
        }));
}

#[test]
fn missing_script_reported() {
    let e = env(&[]);
    let deck = Deck {
        main: ids(&[101]),
        extra: vec![],
        side: vec![],
    };
    assert!(deck
        .check(&e.db, &e.banlist, &e.scripts)
        .contains(&DeckProblem::NoScript(CardId(101))));
}

#[test]
fn normal_monster_without_script_is_fine() {
    let e = env(&[]);
    let deck = Deck {
        main: ids(&[100]),
        extra: vec![],
        side: vec![],
    };
    let problems = deck.check(&e.db, &e.banlist, &e.scripts);
    assert!(!problems
        .iter()
        .any(|p| matches!(p, DeckProblem::NoScript(_))));
    // A Normal Pendulum monster still needs its Pendulum script.
    let deck = Deck {
        main: ids(&[400]),
        extra: vec![],
        side: vec![],
    };
    assert!(deck
        .check(&e.db, &e.banlist, &e.scripts)
        .contains(&DeckProblem::NoScript(CardId(400))));
}

#[test]
fn only_size_problem_for_empty_main() {
    let e = env(&[200]);
    let deck = Deck {
        main: vec![],
        extra: ids(&[200]),
        side: vec![],
    };
    let problems = deck.check(&e.db, &e.banlist, &e.scripts);
    assert_eq!(problems, vec![DeckProblem::MainSize(0)]);
}

#[test]
fn script_dir_lookup() {
    let e = env(&[101]);
    assert!(e.scripts.has_script(CardId(101)));
    assert!(!e.scripts.has_script(CardId(100)));
    assert_eq!(e.scripts.read("constant.lua").unwrap(), b"-- constants");
    assert_eq!(e.scripts.read("c101.lua").unwrap(), b"-- script");
    assert!(e.scripts.read("nope.lua").is_none());
}

#[test]
fn alt_art_uses_original_script() {
    let e = env(&[101]);
    let deck = Deck {
        main: ids(&[104]),
        extra: vec![],
        side: vec![],
    };
    let problems = deck.check(&e.db, &e.banlist, &e.scripts);
    assert!(!problems
        .iter()
        .any(|p| matches!(p, DeckProblem::NoScript(_))));
    // Alias 49 away is not alt art: it needs its own script, reported under its own id.
    let deck = Deck {
        main: ids(&[150]),
        extra: vec![],
        side: vec![],
    };
    assert!(deck
        .check(&e.db, &e.banlist, &e.scripts)
        .contains(&DeckProblem::NoScript(CardId(150))));
}

#[test]
fn side_deck_is_not_checked_for_playability() {
    let e = env(&[]);
    let deck = Deck {
        main: ids(&[100]),
        extra: vec![],
        side: ids(&[101, 999]),
    };
    assert!(deck.check_playable(&e.db, &e.scripts).is_empty());
    let problems = deck.check(&e.db, &e.banlist, &e.scripts);
    assert!(!problems.contains(&DeckProblem::NoScript(CardId(101))));
    assert!(problems.contains(&DeckProblem::UnknownCard(CardId(999))));
    // Main and extra cards are still checked.
    let deck = Deck {
        main: ids(&[101]),
        extra: ids(&[999]),
        side: vec![],
    };
    let problems = deck.check_playable(&e.db, &e.scripts);
    assert!(problems.contains(&DeckProblem::NoScript(CardId(101))));
    assert!(problems.contains(&DeckProblem::UnknownCard(CardId(999))));
}

#[test]
fn side_deck_card_without_script_does_not_fail_check() {
    // The side deck never enters a Duel, so a missing script there is fine.
    let e = env(&[]);
    let deck = Deck {
        main: vec![],
        extra: vec![],
        side: ids(&[101]),
    };
    assert!(!deck
        .check(&e.db, &e.banlist, &e.scripts)
        .iter()
        .any(|p| matches!(p, DeckProblem::NoScript(_))));
}

#[test]
fn unknown_side_deck_card_is_still_reported() {
    let e = env(&[]);
    let deck = Deck {
        main: vec![],
        extra: vec![],
        side: ids(&[999_999]),
    };
    assert!(deck
        .check(&e.db, &e.banlist, &e.scripts)
        .contains(&DeckProblem::UnknownCard(CardId(999_999))));
}

#[test]
fn script_dir_finds_pre_release_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("scripts");
    std::fs::create_dir_all(root.join("official")).unwrap();
    std::fs::create_dir_all(root.join("pre-release")).unwrap();
    std::fs::write(root.join("pre-release").join("c123.lua"), b"-- pre-release").unwrap();
    std::fs::write(root.join("c456.lua"), b"-- root").unwrap();
    std::fs::write(root.join("official").join("c456.lua"), b"-- official").unwrap();
    std::fs::write(root.join("official").join("c789.lua"), b"-- official").unwrap();
    std::fs::write(root.join("pre-release").join("c789.lua"), b"-- pre-release").unwrap();

    let scripts = ScriptDir::new(&root);
    assert!(scripts.has_script(CardId(123)));
    assert_eq!(scripts.read("c123.lua").unwrap(), b"-- pre-release");
    // Search order: root, then official/, then pre-release/.
    assert!(scripts.has_script(CardId(456)));
    assert_eq!(scripts.read("c456.lua").unwrap(), b"-- root");
    assert!(scripts.has_script(CardId(789)));
    assert_eq!(scripts.read("c789.lua").unwrap(), b"-- official");
}

#[test]
#[ignore = "needs synced data/ (cards.cdb + cdb/) and vendor/CardScripts; run with -- --ignored"]
fn recent_meta_deck_is_playable() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let db = CardDb::open_dir(&root.join("data")).unwrap();
    let scripts = ScriptDir::new(root.join("vendor/CardScripts"));
    let text = std::fs::read_to_string(root.join("data/meta_decks.jsonl")).unwrap();
    let first_line = text.lines().next().expect("meta_decks.jsonl is non-empty");
    let meta: jev_yugioh::data::meta_decks::MetaDeck = serde_json::from_str(first_line).unwrap();
    let problems = meta.deck.check_playable(&db, &scripts);
    assert!(
        problems.is_empty(),
        "Meta Deck 0 ({}) not playable: {problems:?}",
        meta.name
    );
}
