use chrono::NaiveDate;
use yugioh_algo::data::meta_decks::parse_page;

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
