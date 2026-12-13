use yugioh_algo::data::banlist::Banlist;
use yugioh_algo::data::cards::CardId;

#[test]
fn parses_limits_and_defaults_to_3() {
    let b = Banlist::parse(include_str!("fixtures/mini.lflist.conf")).unwrap();
    assert_eq!(b.name, "2026.10 TCG");
    assert_eq!(b.limit(CardId(21044178)), 0);
    assert_eq!(b.limit(CardId(14558127)), 1);
    assert_eq!(b.limit(CardId(10000000)), 2);
    assert_eq!(b.limit(CardId(1)), 3);
}

#[test]
fn rejects_text_without_list() {
    assert!(Banlist::parse("# nothing\n").is_err());
}
