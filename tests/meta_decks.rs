use chrono::NaiveDate;
use yugioh_algo::data::meta_decks::{parse_page, scrape, MetaDeck};

const FIXTURE: &str = include_str!("fixtures/getDecks_page.json");

#[test]
fn parses_fixture_page() {
    let decks = parse_page(FIXTURE).unwrap();
    assert_eq!(decks.len(), 2);
    let d = &decks[0];
    assert_eq!(d.deck_num, 749238);
    assert_eq!(d.tournament.as_deref(), Some("Asuncion WCQ Regional"));
    assert_eq!(d.placement.as_deref(), Some("Winner"));
    assert_eq!(d.player_count, Some(47));
    assert_eq!(d.date, NaiveDate::from_ymd_opt(2026, 12, 5));
    assert_eq!(d.deck.main.len(), 41);
    assert_eq!(d.deck.extra.len(), 15);
}

#[test]
fn empty_array_page_yields_no_decks() {
    assert!(parse_page("[]").unwrap().is_empty());
}

#[test]
fn non_json_page_is_error() {
    assert!(parse_page("<html>rate limited</html>").is_err());
}

#[test]
fn missing_side_deck_is_empty() {
    let page = r#"[{"deckNum":1,"deck_name":"x","main_deck":"[\"1\"]","extra_deck":"[]"}]"#;
    let decks = parse_page(page).unwrap();
    assert!(decks[0].deck.side.is_empty());
    assert_eq!(decks[0].date, None);
}

fn seed(dir: &std::path::Path, pages: &[(usize, &str)]) {
    std::fs::create_dir_all(dir.join("raw")).unwrap();
    for (offset, body) in pages {
        std::fs::write(
            dir.join("raw").join(format!("meta_decks_{offset}.json")),
            body,
        )
        .unwrap();
    }
}

#[test]
fn scrape_reads_cached_pages_and_writes_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), &[(0, FIXTURE), (2, "[]")]);
    let report = scrape(dir.path(), false).unwrap();
    assert_eq!((report.pages, report.decks), (1, 2));
    assert!(report.bad_pages.is_empty());
    let text = std::fs::read_to_string(dir.path().join("meta_decks.jsonl")).unwrap();
    let back: Vec<MetaDeck> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(back, parse_page(FIXTURE).unwrap());
}

#[test]
fn scrape_dedupes_by_deck_num() {
    let dir = tempfile::tempdir().unwrap();
    let mut records: Vec<serde_json::Value> = serde_json::from_str(FIXTURE).unwrap();
    let mut fresh = records[0].clone();
    fresh["deckNum"] = 1.into();
    records.push(fresh); // page 2 holds a repeat of deck 749238 (record 0) and a new deck
    let page2 = serde_json::to_string(&[records[0].clone(), records[2].clone()]).unwrap();
    seed(dir.path(), &[(0, FIXTURE), (2, &page2), (4, "[]")]);
    let report = scrape(dir.path(), false).unwrap();
    assert_eq!((report.pages, report.decks), (2, 3));
    let text = std::fs::read_to_string(dir.path().join("meta_decks.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 3);
}

#[test]
fn missing_main_or_extra_deck_is_error() {
    let no_main = r#"[{"deckNum":1,"deck_name":"x","extra_deck":"[]"}]"#;
    let no_extra = r#"[{"deckNum":1,"deck_name":"x","main_deck":"[]"}]"#;
    assert!(parse_page(no_main).is_err());
    assert!(parse_page(no_extra).is_err());
}

#[test]
fn scrape_stops_when_endpoint_ignores_offset() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), &[(0, FIXTURE), (2, FIXTURE), (4, "[]")]);
    let report = scrape(dir.path(), false).unwrap();
    assert_eq!((report.pages, report.decks), (1, 2));
    assert_eq!(report.bad_pages.len(), 1);
    assert_eq!(report.bad_pages[0].0, 2);
    assert!(report.bad_pages[0].1.contains("no new records"));
}
