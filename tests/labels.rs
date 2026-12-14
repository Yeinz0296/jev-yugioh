use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::data::strings::SystemStrings;
use jev_yugioh::engine::decision::CardRef;
use jev_yugioh::engine::labels::{card_label, desc_label, place_zone_label, zone_name};
use ocg_sys as sys;
use rusqlite::Connection;

fn make_card_dir(str1: &str, str2: &str, strings_conf: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.cdb");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text,
            str1 text, str2 text, str3 text, str4 text, str5 text, str6 text, str7 text, str8 text,
            str9 text, str10 text, str11 text, str12 text, str13 text, str14 text, str15 text, str16 text);
         INSERT INTO datas VALUES (100, 3, 0, 0, 33, 1000, 1000, 4, 1, 1, 0);",
    )
    .unwrap();
    c.execute(
        "INSERT INTO texts(id, name, desc, str1, str2) VALUES (100, 'Name', 'card text', ?1, ?2)",
        rusqlite::params![str1, str2],
    )
    .unwrap();
    if let Some(conf) = strings_conf {
        std::fs::write(dir.path().join("strings.conf"), conf).unwrap();
    }
    dir
}

#[test]
fn system_strings_parse() {
    let text = "\
# comment line
!counter 0x1 Spell Counter
!system 1150 Activate
!system 500 Select the card(s) to Tribute
!setname 0x1 Ally of Justice
";
    let strings = SystemStrings::parse(text);
    assert_eq!(strings.get(1150), Some("Activate"));
    assert_eq!(strings.get(500), Some("Select the card(s) to Tribute"));
    assert_eq!(strings.get(9), None);
}

#[test]
fn card_string_label_uses_text() {
    let dir = make_card_dir(
        "Add 1 card",
        "",
        Some("!system 1150 Activate\n!system 500 Select the card(s) to Tribute\n"),
    );
    let db = CardDb::open_dir(dir.path()).unwrap();
    assert_eq!(desc_label(&db, 100u64 << 20), "Name: Add 1 card");
    assert_eq!(desc_label(&db, 1150), "Activate");
    assert_eq!(desc_label(&db, 500), "Select the card(s) to Tribute");
    assert_eq!(desc_label(&db, 99999), "system string 99999");
}

#[test]
fn empty_card_string_falls_back() {
    let dir = make_card_dir("Add 1 card", "", None);
    let db = CardDb::open_dir(dir.path()).unwrap();
    assert_eq!(desc_label(&db, (100u64 << 20) | 1), "Name effect 2");
}

#[test]
fn emz_and_pendulum_zone_names() {
    assert_eq!(
        zone_name(sys::LOCATION_MZONE, 5, false),
        "Extra Monster Zone (left)"
    );
    assert_eq!(
        zone_name(sys::LOCATION_MZONE, 6, false),
        "Extra Monster Zone (right)"
    );
    assert_eq!(
        zone_name(sys::LOCATION_SZONE, 0, false),
        "Spell & Trap Zone 1"
    );
    assert_eq!(
        zone_name(sys::LOCATION_SZONE, 4, false),
        "Spell & Trap Zone 5"
    );
    assert_eq!(
        zone_name(sys::LOCATION_SZONE, 0, true),
        "Spell & Trap Zone 1 (left Pendulum Zone)"
    );
    assert_eq!(
        zone_name(sys::LOCATION_SZONE, 4, true),
        "Spell & Trap Zone 5 (right Pendulum Zone)"
    );
    assert_eq!(place_zone_label(5), "Your Extra Monster Zone (left)");
    assert_eq!(place_zone_label(6), "Your Extra Monster Zone (right)");
    assert_eq!(place_zone_label(8), "Your Spell & Trap Zone 1");
    assert_eq!(place_zone_label(12), "Your Spell & Trap Zone 5");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.cdb");
    let c = Connection::open(&path).unwrap();
    let pendulum_type = sys::TYPE_MONSTER | sys::TYPE_EFFECT | sys::TYPE_PENDULUM;
    c.execute_batch(&format!(
        "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
            type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
         CREATE TABLE texts(id integer primary key, name text, desc text);
         INSERT INTO datas VALUES (100, 3, 0, 0, {}, 0, 0, 0, 0, 0, 0);
         INSERT INTO datas VALUES (101, 3, 0, 0, {}, 1800, 1200, 4, 1, 1, 0);
         INSERT INTO texts VALUES (100, 'Mystical Space Typhoon', '');
         INSERT INTO texts VALUES (101, 'Stargazer Magician', '');",
        sys::TYPE_SPELL,
        pendulum_type,
    ))
    .unwrap();
    let db = CardDb::open(&path).unwrap();

    let spell_ref = CardRef {
        id: CardId(100),
        controller: 0,
        location: sys::LOCATION_SZONE,
        sequence: 0,
    };
    let pend_ref = CardRef {
        id: CardId(101),
        controller: 0,
        location: sys::LOCATION_SZONE,
        sequence: 0,
    };
    let hidden_ref = CardRef {
        id: CardId(0),
        controller: 1,
        location: sys::LOCATION_SZONE,
        sequence: 4,
    };
    assert_eq!(
        card_label(&db, 0, &spell_ref, 0),
        "Mystical Space Typhoon (Spell & Trap Zone 1)"
    );
    assert_eq!(
        card_label(&db, 0, &pend_ref, 0),
        "Stargazer Magician (Spell & Trap Zone 1 (left Pendulum Zone))"
    );
    assert_eq!(
        card_label(&db, 0, &hidden_ref, 0),
        "#0 (opponent's Spell & Trap Zone 5)"
    );
}
