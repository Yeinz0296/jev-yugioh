use crate::data::banlist::Banlist;
use crate::data::cards::{Card, CardDb, CardId};
use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::path::PathBuf;

const TYPE_MONSTER: u32 = 0x1;
const TYPE_NORMAL: u32 = 0x10;
const TYPE_PENDULUM: u32 = 0x100_0000;

const MAIN_RANGE: std::ops::RangeInclusive<usize> = 40..=60;
const EXTRA_MAX: usize = 15;

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Deck {
    pub main: Vec<CardId>,
    pub extra: Vec<CardId>,
    pub side: Vec<CardId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeckProblem {
    UnknownCard(CardId),
    NoScript(CardId),
    MainSize(usize),
    ExtraSize(usize),
    WrongSection(CardId),
    TooManyCopies { id: CardId, count: usize, limit: u8 },
}

/// A directory of ocgcore Lua scripts (a CardScripts checkout).
#[derive(Debug, Clone)]
pub struct ScriptDir {
    root: PathBuf,
}

impl ScriptDir {
    pub fn new(root: impl Into<PathBuf>) -> ScriptDir {
        ScriptDir { root: root.into() }
    }

    fn resolve(&self, name: &str) -> Option<PathBuf> {
        [
            self.root.join(name),
            self.root.join("official").join(name),
            self.root.join("pre-release").join(name),
        ]
        .into_iter()
        .find(|p| p.is_file())
    }

    pub fn has_script(&self, id: CardId) -> bool {
        self.resolve(&format!("c{}.lua", id.0)).is_some()
    }

    /// Reads a script by file name, looking in the root, then `official/`, then
    /// `pre-release/`.
    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.resolve(name)?).ok()
    }
}

/// ocgcore needs no script for a plain Normal Monster (Normal Pendulums do need one).
fn needs_script(card: &Card) -> bool {
    let plain_normal = card.kind & TYPE_MONSTER != 0
        && card.kind & TYPE_NORMAL != 0
        && card.kind & TYPE_PENDULUM == 0;
    !plain_normal
}

/// The id whose script ocgcore loads: the alias for alternate artwork
/// (within 10 of the card's own id), else the card's own id.
fn script_id(card: &Card) -> CardId {
    match card.alias {
        Some(a) if a.0 < card.id.0 + 10 && card.id.0 < a.0 + 10 => a,
        _ => card.id,
    }
}

/// `UnknownCard` and `NoScript` problems for `ids`, each id at most once.
fn playability_problems<'a>(
    ids: impl Iterator<Item = &'a CardId>,
    db: &CardDb,
    scripts: &ScriptDir,
) -> Vec<DeckProblem> {
    let mut problems = Vec::new();
    for &id in ids {
        let problem = match db.get(id) {
            None => DeckProblem::UnknownCard(id),
            Some(card) if needs_script(card) && !scripts.has_script(script_id(card)) => {
                DeckProblem::NoScript(id)
            }
            Some(_) => continue,
        };
        if !problems.contains(&problem) {
            problems.push(problem);
        }
    }
    problems
}

impl Deck {
    pub fn from_ydk(text: &str) -> Result<Deck> {
        let mut deck = Deck::default();
        let mut section: Option<u8> = None;
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match line {
                "#main" => section = Some(0),
                "#extra" => section = Some(1),
                "!side" => section = Some(2),
                _ if line.starts_with('#') => {}
                _ => {
                    let id: u32 = line
                        .parse()
                        .map_err(|_| anyhow::anyhow!("line {}: bad card id '{line}'", n + 1))?;
                    match section {
                        Some(0) => deck.main.push(CardId(id)),
                        Some(1) => deck.extra.push(CardId(id)),
                        Some(2) => deck.side.push(CardId(id)),
                        _ => bail!(
                            "line {}: card id outside a #main, #extra or !side section",
                            n + 1
                        ),
                    }
                }
            }
        }
        Ok(deck)
    }

    pub fn to_ydk(&self) -> String {
        let mut out = String::from("#created by jev-yugioh\n#main\n");
        for id in &self.main {
            out.push_str(&format!("{}\n", id.0));
        }
        out.push_str("#extra\n");
        for id in &self.extra {
            out.push_str(&format!("{}\n", id.0));
        }
        out.push_str("!side\n");
        for id in &self.side {
            out.push_str(&format!("{}\n", id.0));
        }
        out
    }

    /// Checks that the engine can run every card it loads (main and extra;
    /// the side deck never enters a Duel): each id exists in `db` and has a
    /// script when it needs one. Returns only `UnknownCard` and `NoScript`
    /// problems, each id at most once.
    pub fn check_playable(&self, db: &CardDb, scripts: &ScriptDir) -> Vec<DeckProblem> {
        playability_problems(self.main.iter().chain(&self.extra), db, scripts)
    }

    /// Checks the Deck against TCG construction rules. Empty means legal.
    pub fn check(&self, db: &CardDb, banlist: &Banlist, scripts: &ScriptDir) -> Vec<DeckProblem> {
        let mut problems = Vec::new();
        let mut copies: BTreeMap<CardId, usize> = BTreeMap::new();

        if !MAIN_RANGE.contains(&self.main.len()) {
            problems.push(DeckProblem::MainSize(self.main.len()));
        }
        if self.extra.len() > EXTRA_MAX {
            problems.push(DeckProblem::ExtraSize(self.extra.len()));
        }
        problems.extend(self.check_playable(db, scripts));
        // The side deck never enters a Duel: its cards must exist, but need no script.
        for &id in &self.side {
            let problem = DeckProblem::UnknownCard(id);
            if db.get(id).is_none() && !problems.contains(&problem) {
                problems.push(problem);
            }
        }

        // (id, section): 0 main, 1 extra, 2 side
        let all = self
            .main
            .iter()
            .map(|&id| (id, 0))
            .chain(self.extra.iter().map(|&id| (id, 1)))
            .chain(self.side.iter().map(|&id| (id, 2)));
        for (id, section) in all {
            let Some(card) = db.get(id) else { continue };
            *copies.entry(card.base_id()).or_insert(0) += 1;
            let wrong = match section {
                0 => card.is_extra_deck(),
                1 => !card.is_extra_deck(),
                _ => false,
            };
            if wrong {
                problems.push(DeckProblem::WrongSection(id));
            }
        }

        for (id, count) in copies {
            let limit = banlist.limit(id);
            if count > limit as usize {
                problems.push(DeckProblem::TooManyCopies { id, count, limit });
            }
        }
        problems
    }
}

impl std::fmt::Display for DeckProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeckProblem::UnknownCard(id) => write!(f, "card {} is not in the card database", id.0),
            DeckProblem::NoScript(id) => write!(f, "card {} has no script", id.0),
            DeckProblem::MainSize(n) => write!(f, "main deck has {n} cards (needs 40 to 60)"),
            DeckProblem::ExtraSize(n) => write!(f, "extra deck has {n} cards (at most 15)"),
            DeckProblem::WrongSection(id) => {
                write!(f, "card {} is in the wrong deck section", id.0)
            }
            DeckProblem::TooManyCopies { id, count, limit } => {
                write!(f, "card {} appears {count} times (limit {limit})", id.0)
            }
        }
    }
}
