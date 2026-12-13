use crate::data::cards::CardId;
use crate::data::deck::Deck;
use anyhow::{Context, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

const PAGE_URL: &str =
    "https://ygoprodeck.com/api/decks/getDecks.php?format=Tournament%20Meta%20Decks";
const MIN_INTERVAL: Duration = Duration::from_secs(1);

/// A tournament-winning Deck scraped from YGOPRODeck.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaDeck {
    pub deck_num: u64,
    pub name: String,
    pub tournament: Option<String>,
    pub placement: Option<String>,
    pub player_count: Option<u32>,
    pub date: Option<NaiveDate>,
    pub deck: Deck,
}

#[derive(Debug, Default)]
pub struct ScrapeReport {
    pub pages: usize,
    pub decks: usize,
    pub bad_pages: Vec<(usize, String)>,
}

#[derive(Deserialize)]
struct RawRecord {
    #[serde(rename = "deckNum")]
    deck_num: u64,
    deck_name: String,
    #[serde(default)]
    deck_description: Option<String>,
    main_deck: String,
    extra_deck: String,
    #[serde(default)]
    side_deck: Option<String>,
    #[serde(default, rename = "tournamentName")]
    tournament_name: Option<String>,
    #[serde(default, rename = "tournamentPlacement")]
    tournament_placement: Option<String>,
    #[serde(default, rename = "tournamentPlayerCount")]
    tournament_player_count: Option<u32>,
}

fn parse_ids(section: Option<&str>) -> Result<Vec<CardId>> {
    let Some(section) = section else {
        return Ok(Vec::new());
    };
    let ids: Vec<String> =
        serde_json::from_str(section).context("card list is not a JSON array of strings")?;
    ids.iter()
        .map(|s| {
            s.parse::<u32>()
                .map(CardId)
                .with_context(|| format!("bad card id '{s}'"))
        })
        .collect()
}

/// Reads the date from the `<p>Tournament: ... – December 5th 2026</p>` line.
fn parse_date(description: &str) -> Option<NaiveDate> {
    let start = description.find("<p>Tournament:")?;
    let line = &description[start..];
    let line = &line[..line.find("</p>")?];
    let tail = line.rsplit(['–', ';', '-']).next()?.trim();
    let words: Vec<&str> = tail.split_whitespace().collect();
    let [month, day, year] = words[..] else {
        return None;
    };
    let day = day.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    NaiveDate::parse_from_str(&format!("{month} {day} {year}"), "%B %d %Y").ok()
}

fn convert(r: RawRecord) -> Result<MetaDeck> {
    Ok(MetaDeck {
        deck_num: r.deck_num,
        name: r.deck_name,
        tournament: r.tournament_name,
        placement: r.tournament_placement,
        player_count: r.tournament_player_count,
        date: r.deck_description.as_deref().and_then(parse_date),
        deck: Deck {
            main: parse_ids(Some(&r.main_deck))?,
            extra: parse_ids(Some(&r.extra_deck))?,
            side: parse_ids(r.side_deck.as_deref())?,
        },
    })
}

/// Parses one page of the `getDecks.php` endpoint (a JSON array of records).
pub fn parse_page(json: &str) -> Result<Vec<MetaDeck>> {
    let records: Vec<RawRecord> =
        serde_json::from_str(json).context("page is not a JSON array of Deck records")?;
    records
        .into_iter()
        .map(|r| {
            let n = r.deck_num;
            convert(r).with_context(|| format!("deck {n}"))
        })
        .collect()
}

/// Walks the endpoint from offset 0, caching raw pages in `data_dir/raw/` and writing
/// `data_dir/meta_decks.jsonl`. Cached pages are never refetched unless `refresh`.
/// A bad page is recorded in the report and ends the walk; a later run resumes there.
pub fn scrape(data_dir: &Path, refresh: bool) -> Result<ScrapeReport> {
    let raw_dir = data_dir.join("raw");
    fs::create_dir_all(&raw_dir)?;
    let client = reqwest::blocking::Client::builder()
        .user_agent("yugioh-algo/0.1")
        .timeout(Duration::from_secs(30))
        .build()?;

    let mut report = ScrapeReport::default();
    let mut seen = HashSet::new();
    let mut all = Vec::new();
    let mut last_request: Option<Instant> = None;
    let mut offset = 0usize;
    loop {
        let cache = raw_dir.join(format!("meta_decks_{offset}.json"));
        let cached = if refresh {
            None
        } else {
            fs::read_to_string(&cache).ok()
        };
        let (body, fetched) = match cached {
            Some(b) => (b, false),
            None => {
                if let Some(t) = last_request {
                    sleep(MIN_INTERVAL.saturating_sub(t.elapsed()));
                }
                let result = client
                    .get(format!("{PAGE_URL}&offset={offset}"))
                    .send()
                    .and_then(|r| r.error_for_status())
                    .and_then(|r| r.text());
                last_request = Some(Instant::now());
                match result {
                    Ok(b) => (b, true),
                    Err(e) => {
                        report.bad_pages.push((offset, e.to_string()));
                        break;
                    }
                }
            }
        };
        let decks = match parse_page(&body) {
            Ok(d) => d,
            Err(e) => {
                report.bad_pages.push((offset, format!("{e:#}")));
                break;
            }
        };
        if decks.is_empty() {
            break;
        }
        let before = all.len();
        let count = decks.len();
        for d in decks {
            if seen.insert(d.deck_num) {
                all.push(d);
            }
        }
        if all.len() == before {
            report.bad_pages.push((
                offset,
                "no new records (endpoint may ignore offset)".to_string(),
            ));
            break;
        }
        if fetched {
            write_atomic(&cache, body.as_bytes())?;
        }
        report.pages += 1;
        offset += count;
    }

    let mut out = String::new();
    for d in &all {
        out.push_str(&serde_json::to_string(d)?);
        out.push('\n');
    }
    write_atomic(&data_dir.join("meta_decks.jsonl"), out.as_bytes())?;
    report.decks = all.len();
    Ok(report)
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = dest.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    fs::rename(&tmp, dest)?;
    Ok(())
}
