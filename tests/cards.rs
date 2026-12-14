use jev_yugioh::data::cards::{CardDb, CardId};
use rusqlite::Connection;
use std::path::PathBuf;

fn make_db(dir: &tempfile::TempDir) -> PathBuf {
    let path = dir.path().join("mini.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text,
            str1 text, str2 text, str3 text, str4 text, str5 text, str6 text, str7 text, str8 text,
            str9 text, str10 text, str11 text, str12 text, str13 text, str14 text, str15 text, str16 text);
         INSERT INTO datas VALUES (100, 3, 0, 0, 67108897, 2300, 10, 2, 1, 1, 0);
         INSERT INTO datas VALUES (200, 3, 0, 131073, 16777249, 2500, 2000, 134742020, 2, 4, 0);
         INSERT INTO datas VALUES (201, 3, 200, 0, 33, 2500, 2000, 4, 2, 4, 0);
         INSERT INTO datas VALUES (300, 3, 0, 0, 33, 1000, 1000, 4, 1, 1, 0);
         INSERT INTO texts(id,name,desc) VALUES (100,'Linky','link text');
         INSERT INTO texts(id,name,desc) VALUES (200,'Pendy','pend text');
         INSERT INTO texts(id,name,desc) VALUES (201,'Pendy Alt','alt');",
    )
    .unwrap();
    path
}

#[test]
fn decodes_packed_fields() {
    let dir = tempfile::tempdir().unwrap();
    let db = CardDb::open(&make_db(&dir)).unwrap();
    let link = db.get(CardId(100)).unwrap();
    assert_eq!(link.link_marker, 0x0A);
    assert_eq!(link.defense, 0);
    assert_eq!(link.attack, 2300);
    assert_eq!(link.level, 2);
    assert_eq!(link.name, "Linky");
    assert!(link.is_extra_deck());
    let pend = db.get(CardId(200)).unwrap();
    assert_eq!((pend.lscale, pend.rscale, pend.level), (8, 8, 4));
    assert_eq!(pend.setcodes, vec![1, 2]);
    assert_eq!(pend.defense, 2000);
    assert!(!pend.is_extra_deck());
}

#[test]
fn alias_resolves_base_id() {
    let dir = tempfile::tempdir().unwrap();
    let db = CardDb::open(&make_db(&dir)).unwrap();
    let alt = db.get(CardId(201)).unwrap();
    assert_eq!(alt.alias, Some(CardId(200)));
    assert_eq!(alt.base_id(), CardId(200));
    assert_eq!(db.get(CardId(200)).unwrap().base_id(), CardId(200));
}

#[test]
fn counts_and_missing_text_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = CardDb::open(&make_db(&dir)).unwrap();
    assert_eq!(db.len(), 4);
    assert_eq!(db.get(CardId(300)).unwrap().name, "");
    assert!(db.get(CardId(999)).is_none());
}

fn write_mini_cdb(path: &std::path::Path, rows: &[(u32, &str)]) {
    let c = Connection::open(path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);",
    )
    .unwrap();
    for &(id, name) in rows {
        c.execute(
            "INSERT INTO datas VALUES (?1, 3, 0, 0, 33, 1000, 1000, 4, 1, 1, 0)",
            [id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO texts(id, name, desc) VALUES (?1, ?2, 'text')",
            rusqlite::params![id, name],
        )
        .unwrap();
    }
}

#[test]
fn open_dir_merges_extra_databases_and_keeps_cards_cdb_first() {
    let dir = tempfile::tempdir().unwrap();
    write_mini_cdb(
        &dir.path().join("cards.cdb"),
        &[(100, "Main Version"), (200, "Only Main")],
    );
    // Works when cdb/ is missing.
    let db = CardDb::open_dir(dir.path()).unwrap();
    assert_eq!(db.len(), 2);

    let cdb_dir = dir.path().join("cdb");
    std::fs::create_dir_all(&cdb_dir).unwrap();
    write_mini_cdb(
        &cdb_dir.join("a.cdb"),
        &[(100, "Override Attempt"), (300, "From A"), (400, "A First")],
    );
    write_mini_cdb(
        &cdb_dir.join("x.cdb"),
        &[(400, "X Second"), (500, "Only Extra")],
    );

    let db = CardDb::open_dir(dir.path()).unwrap();
    assert_eq!(db.len(), 5);
    assert_eq!(db.get(CardId(100)).unwrap().name, "Main Version");
    assert_eq!(db.get(CardId(200)).unwrap().name, "Only Main");
    assert_eq!(db.get(CardId(300)).unwrap().name, "From A");
    assert_eq!(db.get(CardId(400)).unwrap().name, "A First");
    assert_eq!(db.get(CardId(500)).unwrap().name, "Only Extra");
}
