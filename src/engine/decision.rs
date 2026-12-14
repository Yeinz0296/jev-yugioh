//! Turning the engine's `MSG_SELECT_*` / `MSG_ANNOUNCE_*` / sort / RPS
//! messages into a [`Decision`] (a list of options) and a chosen subset of
//! options back into the response bytes ocgcore expects.
//!
//! Message layouts and response checks follow `vendor/ygopro-core/playerop.cpp`,
//! which writes every one of these messages and parses every response.

use super::reader::Reader;
use super::RawMessage;
use crate::data::cards::{Card, CardDb, CardId};
use anyhow::{bail, Context, Result};
use ocg_sys as sys;
use std::collections::BTreeSet;

/// A card an option is about, where it was when the engine asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CardRef {
    pub id: CardId,
    pub controller: u8,
    /// `LOCATION_*` bits (`LOCATION_OVERLAY` for Xyz material).
    pub location: u32,
    pub sequence: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Action {
    Summon,
    SpecialSummon,
    Reposition,
    SetMonster,
    SetSpellTrap,
    Activate,
    ToBattlePhase,
    ToMainPhase2,
    ToEndPhase,
    Attack,
    Chain,
    PassChain,
    Yes,
    No,
    /// Choose this card / option / sort position.
    Pick,
    /// Stop selecting (`MSG_SELECT_UNSELECT_CARD`).
    Finish,
    /// One zone bit in the engine's place flag layout: bits 0-6 the deciding
    /// player's Monster Zones, 8-15 their Spell & Trap Zones, 16-31 the same
    /// for the opponent.
    Place {
        zone: u32,
    },
    /// A `POS_*` value.
    Position(u32),
    /// A race bit, attribute bit, card code, number or hand (1 Rock, 2 Paper,
    /// 3 Scissors), depending on the [`DecisionKind`].
    Announce(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionOption {
    pub action: Action,
    pub card: Option<CardRef>,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DecisionKind {
    IdleCommand,
    BattleCommand,
    EffectYesNo,
    YesNo,
    Option,
    SelectCard,
    SelectChain,
    SelectPlace,
    SelectPosition,
    SelectTribute,
    SelectSum,
    SelectUnselectCard,
    SelectCounter,
    SortChain,
    SortCard,
    SelectDisfield,
    AnnounceRace,
    AnnounceAttribute,
    AnnounceCard,
    AnnounceNumber,
    RockPaperScissors,
}

/// One question the engine asks a player. Answer it by choosing between
/// `min` and `max` distinct indices into `options` and passing them to
/// [`Decision::encode`]. For sorts, the order of the chosen indices is the
/// new order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub player: u8,
    pub kind: DecisionKind,
    pub options: Vec<DecisionOption>,
    pub min: usize,
    pub max: usize,
    /// Per option, the raw number its response is built from.
    values: Vec<i64>,
    rule: Rule,
}

/// How chosen options become response bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rule {
    /// `i32` value of the single chosen option.
    Single,
    /// `[i32 0][u32 n][u32 index]*`; an empty choice is `i32 -1` (cancel)
    /// when the engine allows it.
    Cards {
        cancel_on_empty: bool,
        check: SumCheck,
    },
    /// `[i32 1][i32 index]`, or `i32 -1` for Finish.
    UnselectCard,
    /// `[u8 player][u8 location][u8 sequence]` per chosen zone.
    Places,
    /// `i16` counters to remove, per card in message order.
    Counter { cards: usize },
    /// `i8` rank per card in message order.
    Sort,
    /// OR of the chosen values, as a little-endian integer of `bytes` bytes.
    Mask { bytes: usize },
}

/// Extra validity checks the engine applies to card selections.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SumCheck {
    None,
    /// The release values of the chosen cards must add up to at least `min`.
    Tribute {
        min: u32,
        params: Vec<u32>,
    },
    /// `MSG_SELECT_SUM` with an exact target.
    Exact {
        acc: i32,
        must: Vec<u32>,
        params: Vec<u32>,
    },
    /// `MSG_SELECT_SUM` where the total must reach `acc` and no chosen card
    /// may be superfluous.
    AtLeast {
        acc: i32,
        must: Vec<u32>,
        params: Vec<u32>,
    },
}

/// A short snake_case name for a decision message id (used for fixture
/// files); `None` for messages that are not decisions.
pub fn decision_message_name(kind: u8) -> Option<&'static str> {
    Some(match u32::from(kind) {
        sys::MSG_SELECT_BATTLECMD => "select_battlecmd",
        sys::MSG_SELECT_IDLECMD => "select_idlecmd",
        sys::MSG_SELECT_EFFECTYN => "select_effectyn",
        sys::MSG_SELECT_YESNO => "select_yesno",
        sys::MSG_SELECT_OPTION => "select_option",
        sys::MSG_SELECT_CARD => "select_card",
        sys::MSG_SELECT_CHAIN => "select_chain",
        sys::MSG_SELECT_PLACE => "select_place",
        sys::MSG_SELECT_POSITION => "select_position",
        sys::MSG_SELECT_TRIBUTE => "select_tribute",
        sys::MSG_SORT_CHAIN => "sort_chain",
        sys::MSG_SELECT_COUNTER => "select_counter",
        sys::MSG_SELECT_SUM => "select_sum",
        sys::MSG_SELECT_DISFIELD => "select_disfield",
        sys::MSG_SORT_CARD => "sort_card",
        sys::MSG_SELECT_UNSELECT_CARD => "select_unselect_card",
        sys::MSG_ROCK_PAPER_SCISSORS => "rock_paper_scissors",
        sys::MSG_ANNOUNCE_RACE => "announce_race",
        sys::MSG_ANNOUNCE_ATTRIB => "announce_attrib",
        sys::MSG_ANNOUNCE_CARD => "announce_card",
        sys::MSG_ANNOUNCE_NUMBER => "announce_number",
        _ => return None,
    })
}

impl Decision {
    /// Parses a decision message. Returns `None` for messages that ask
    /// nothing. `known_ids` (every card in both Decks) are the names offered
    /// for `MSG_ANNOUNCE_CARD`.
    pub fn parse(msg: &RawMessage, db: &CardDb, known_ids: &[CardId]) -> Result<Option<Decision>> {
        let Some(name) = decision_message_name(msg.kind) else {
            return Ok(None);
        };
        let mut p = Parser {
            r: Reader::new(&msg.body),
            db,
            player: 0,
            d: Builder::default(),
            overlay_index: 0,
        };
        p.player = p.r.u8()?;
        if p.player > 1 {
            bail!("{name}: bad player {}", p.player);
        }
        let (kind, rule, min, max) = p
            .parse(msg.kind, known_ids)
            .with_context(|| format!("parsing {name}"))?;
        let Builder {
            mut options,
            values,
        } = p.d;
        disambiguate(&mut options);
        if options.is_empty() {
            bail!("{name}: the engine offered no options");
        }
        let max = max.min(options.len());
        if min > max {
            bail!("{name}: must choose {min} of only {max} options");
        }
        Ok(Some(Decision {
            player: p.player,
            kind,
            options,
            min,
            max,
            values,
            rule,
        }))
    }

    /// Returns the only legal answer when there is no real choice: either a
    /// single mandatory option (`options.len() == 1 && min == 1`), or a
    /// non-sort selection where every option must be chosen
    /// (`min == options.len() && max == options.len()`). Verifies the candidate
    /// with [`Decision::encode`] so sum/tribute constraints that reject the
    /// all-indices answer return `None`.
    pub fn forced(&self) -> Option<Vec<usize>> {
        let candidate = if self.options.len() == 1 && self.min == 1 {
            vec![0]
        } else if !matches!(self.kind, DecisionKind::SortChain | DecisionKind::SortCard)
            && self.min == self.options.len()
            && self.max == self.options.len()
        {
            (0..self.options.len()).collect()
        } else {
            return None;
        };
        self.encode(&candidate).ok().map(|_| candidate)
    }

    /// Builds the engine response for the chosen option indices. Fails when
    /// the choice is one the engine would reject (wrong count, duplicates,
    /// out-of-range indices, or sums that do not add up).
    pub fn encode(&self, chosen: &[usize]) -> Result<Vec<u8>> {
        if chosen.len() < self.min || chosen.len() > self.max {
            bail!(
                "{:?}: chose {} options, need {}..={}",
                self.kind,
                chosen.len(),
                self.min,
                self.max
            );
        }
        let mut seen = BTreeSet::new();
        for &i in chosen {
            if i >= self.options.len() {
                bail!("{:?}: option {i} of {}", self.kind, self.options.len());
            }
            if !seen.insert(i) {
                bail!("{:?}: option {i} chosen twice", self.kind);
            }
        }
        let values: Vec<i64> = chosen.iter().map(|&i| self.values[i]).collect();
        let mut out = Vec::new();
        match &self.rule {
            Rule::Single => out.extend((values[0] as i32).to_le_bytes()),
            Rule::Cards {
                cancel_on_empty,
                check,
            } => {
                if values.is_empty() && *cancel_on_empty {
                    out.extend((-1i32).to_le_bytes());
                } else {
                    let indices: Vec<usize> = values.iter().map(|&v| v as usize).collect();
                    check.verify(&indices)?;
                    out.extend(0i32.to_le_bytes());
                    out.extend((indices.len() as u32).to_le_bytes());
                    for i in indices {
                        out.extend((i as u32).to_le_bytes());
                    }
                }
            }
            Rule::UnselectCard => {
                if values[0] < 0 {
                    out.extend((-1i32).to_le_bytes());
                } else {
                    out.extend(1i32.to_le_bytes());
                    out.extend((values[0] as i32).to_le_bytes());
                }
            }
            Rule::Places => {
                for v in values {
                    let bit = v as u32;
                    let player = if bit >= 16 {
                        1 - self.player
                    } else {
                        self.player
                    };
                    let location = if bit % 16 < 8 {
                        sys::LOCATION_MZONE
                    } else {
                        sys::LOCATION_SZONE
                    };
                    out.extend([player, location as u8, (bit % 8) as u8]);
                }
            }
            Rule::Counter { cards } => {
                let mut removed = vec![0i16; *cards];
                for v in values {
                    removed[v as usize] += 1;
                }
                for n in removed {
                    out.extend(n.to_le_bytes());
                }
            }
            Rule::Sort => {
                let mut ranks = vec![0u8; self.options.len()];
                for (rank, &i) in chosen.iter().enumerate() {
                    ranks[i] = rank as u8;
                }
                out = ranks;
            }
            Rule::Mask { bytes } => {
                let mask = values.iter().fold(0u64, |m, &v| m | v as u64);
                out.extend(&mask.to_le_bytes()[..*bytes]);
            }
        }
        Ok(out)
    }
}

impl SumCheck {
    fn verify(&self, chosen: &[usize]) -> Result<()> {
        let pick = |params: &[u32]| -> Vec<u32> { chosen.iter().map(|&i| params[i]).collect() };
        match self {
            SumCheck::None => {}
            SumCheck::Tribute { min, params } => {
                let total: u32 = pick(params).iter().sum();
                if total < *min {
                    bail!("tributes worth {total}, need {min}");
                }
            }
            SumCheck::Exact { acc, must, params } => {
                let all: Vec<i32> = must
                    .iter()
                    .chain(&pick(params))
                    .map(|&p| p as i32)
                    .collect();
                if !sum_check_exact(&all, 0, *acc) {
                    bail!("selected values cannot add up to exactly {acc}");
                }
            }
            SumCheck::AtLeast { acc, must, params } => {
                let (mut sum, mut most, mut least) = (0i32, 0i32, i32::MAX);
                for &p in must.iter().chain(&pick(params)) {
                    let (o1, o2) = ((p & 0xffff) as i32, (p >> 16) as i32);
                    let small = if o2 != 0 && o2 < o1 { o2 } else { o1 };
                    sum += small;
                    most += o1.max(o2);
                    least = least.min(small);
                }
                if most < *acc || sum - least >= *acc {
                    bail!("selected values must reach {acc} with no card to spare");
                }
            }
        }
        Ok(())
    }
}

/// `select_sum_check1` from playerop.cpp: each value is `o1 | o2 << 16`, and
/// each card counts as either `o1` or (if non-zero) `o2`.
fn sum_check_exact(values: &[i32], index: usize, acc: i32) -> bool {
    if acc == 0 || index == values.len() {
        return false;
    }
    let (o1, o2) = (values[index] & 0xffff, values[index] >> 16);
    if index == values.len() - 1 {
        return acc == o1 || acc == o2;
    }
    (acc > o1 && sum_check_exact(values, index + 1, acc - o1))
        || (o2 > 0 && acc > o2 && sum_check_exact(values, index + 1, acc - o2))
}

#[derive(Default)]
struct Builder {
    options: Vec<DecisionOption>,
    values: Vec<i64>,
}

impl Builder {
    fn push(&mut self, action: Action, card: Option<CardRef>, label: String, value: i64) {
        self.options.push(DecisionOption {
            action,
            card,
            label,
        });
        self.values.push(value);
    }
}

struct Parser<'a> {
    r: Reader<'a>,
    db: &'a CardDb,
    player: u8,
    d: Builder,
    /// Material index of the last card read with `loc_info` (its position
    /// field); only meaningful when that card is Xyz material.
    overlay_index: u32,
}

/// How a card's location is laid out in a message.
#[derive(Clone, Copy)]
enum Loc {
    /// controller u8, location u8, sequence u32
    Seq32,
    /// controller u8, location u8, sequence u8
    Seq8,
    /// controller u8, location u8, sequence u32, position u32 (`loc_info`)
    Info,
    /// controller u8, location u32, sequence u32
    Loc32,
}

type Parsed = (DecisionKind, Rule, usize, usize);

const CARD_INFO_SIZE: usize = 14;

impl Parser<'_> {
    fn card(&mut self, loc: Loc) -> Result<CardRef> {
        let id = CardId(self.r.u32()?);
        let controller = self.r.u8()?;
        let (location, sequence) = match loc {
            Loc::Seq32 => {
                self.overlay_index = 0;
                (u32::from(self.r.u8()?), self.r.u32()?)
            }
            Loc::Seq8 => {
                self.overlay_index = 0;
                (u32::from(self.r.u8()?), u32::from(self.r.u8()?))
            }
            Loc::Info => {
                let l = (u32::from(self.r.u8()?), self.r.u32()?);
                // For Xyz material, the position field is the material index.
                self.overlay_index = self.r.u32()?;
                l
            }
            Loc::Loc32 => {
                self.overlay_index = 0;
                (self.r.u32()?, self.r.u32()?)
            }
        };
        Ok(CardRef {
            id,
            controller,
            location,
            sequence,
        })
    }

    fn name(&self, id: CardId) -> String {
        card_name(self.db, id)
    }

    /// "Alpha (opponent's Monster Zone 2)". Call right after reading the
    /// card, while `overlay_index` still belongs to it.
    fn card_label(&self, c: &CardRef) -> String {
        format!("{} ({})", self.name(c.id), self.place(c))
    }

    /// Where a card is, 1-based: "hand 3", "GY 7", "Monster Zone 2",
    /// "material 1 of Monster Zone 3", prefixed "opponent's " when the
    /// opponent controls it.
    fn place(&self, c: &CardRef) -> String {
        let whose = if c.controller == self.player {
            ""
        } else {
            "opponent's "
        };
        let seq = c.sequence + 1;
        let zone = |loc: u32| match loc {
            sys::LOCATION_MZONE => format!("Monster Zone {seq}"),
            sys::LOCATION_SZONE if c.sequence == 5 => "Field Zone".to_string(),
            sys::LOCATION_SZONE => format!("Spell & Trap Zone {seq}"),
            sys::LOCATION_DECK => format!("Deck {seq}"),
            sys::LOCATION_HAND => format!("hand {seq}"),
            sys::LOCATION_GRAVE => format!("GY {seq}"),
            sys::LOCATION_REMOVED => format!("banished {seq}"),
            sys::LOCATION_EXTRA => format!("Extra Deck {seq}"),
            other => format!("location {other:#x} {seq}"),
        };
        let what = if c.location & sys::LOCATION_OVERLAY != 0 {
            // Material sits under the monster in the zone its host occupies.
            let host = zone(c.location & !sys::LOCATION_OVERLAY);
            format!("material {} of {host}", self.overlay_index + 1)
        } else {
            zone(c.location)
        };
        format!("{whose}{what}")
    }

    /// "Beta effect 2" for a card string description, "" for none.
    fn desc(&self, desc: u64) -> String {
        desc_label(self.db, desc)
    }

    fn effect_label(&self, verb: &str, c: &CardRef, desc: u64) -> String {
        let (code, index) = (desc >> 20, desc & 0xfffff);
        let what = if desc == 0 {
            self.name(c.id)
        } else if code == u64::from(c.id.0) {
            format!("{} effect {}", self.name(c.id), index + 1)
        } else {
            format!("{} ({})", self.name(c.id), self.desc(desc))
        };
        format!("{verb} {what} ({})", self.place(c))
    }

    fn parse(&mut self, kind: u8, known: &[CardId]) -> Result<Parsed> {
        match u32::from(kind) {
            sys::MSG_SELECT_IDLECMD => self.idle(),
            sys::MSG_SELECT_BATTLECMD => self.battle(),
            sys::MSG_SELECT_EFFECTYN => {
                let c = self.card(Loc::Info)?;
                let desc = self.r.u64()?;
                let yes = self.effect_label("Use", &c, desc);
                self.d.push(Action::Yes, Some(c), yes, 1);
                let no = format!("Don't use {}", self.card_label(&c));
                self.d.push(Action::No, Some(c), no, 0);
                Ok((DecisionKind::EffectYesNo, Rule::Single, 1, 1))
            }
            sys::MSG_SELECT_YESNO => {
                let desc = self.r.u64()?;
                let desc = self.desc(desc);
                self.d.push(Action::Yes, None, format!("Yes ({desc})"), 1);
                self.d.push(Action::No, None, format!("No ({desc})"), 0);
                Ok((DecisionKind::YesNo, Rule::Single, 1, 1))
            }
            sys::MSG_SELECT_OPTION => {
                let n = self.r.count8(8)?;
                for i in 0..n {
                    let desc = self.r.u64()?;
                    let label = self.desc(desc);
                    self.d.push(Action::Pick, None, label, i as i64);
                }
                Ok((DecisionKind::Option, Rule::Single, 1, 1))
            }
            sys::MSG_SELECT_CARD => self.select_card(),
            sys::MSG_SELECT_CHAIN => self.chain(),
            sys::MSG_SELECT_PLACE => self.place_zones(DecisionKind::SelectPlace),
            sys::MSG_SELECT_DISFIELD => self.place_zones(DecisionKind::SelectDisfield),
            sys::MSG_SELECT_POSITION => {
                let id = CardId(self.r.u32()?);
                let positions = self.r.u8()?;
                for (pos, text) in [
                    (sys::POS_FACEUP_ATTACK, "face-up Attack"),
                    (sys::POS_FACEDOWN_ATTACK, "face-down Attack"),
                    (sys::POS_FACEUP_DEFENSE, "face-up Defense"),
                    (sys::POS_FACEDOWN_DEFENSE, "face-down Defense"),
                ] {
                    if u32::from(positions) & pos != 0 {
                        let label = format!("{} in {text} Position", self.name(id));
                        self.d
                            .push(Action::Position(pos), None, label, i64::from(pos));
                    }
                }
                Ok((DecisionKind::SelectPosition, Rule::Single, 1, 1))
            }
            sys::MSG_SELECT_TRIBUTE => self.tribute(),
            sys::MSG_SELECT_SUM => self.sum(),
            sys::MSG_SELECT_UNSELECT_CARD => self.unselect(),
            sys::MSG_SELECT_COUNTER => self.counter(),
            sys::MSG_SORT_CHAIN => self.sort(DecisionKind::SortChain),
            sys::MSG_SORT_CARD => self.sort(DecisionKind::SortCard),
            sys::MSG_ANNOUNCE_RACE => {
                let count = usize::from(self.r.u8()?);
                let available = self.r.u64()?;
                for bit in (0..64).map(|b| 1u64 << b).filter(|b| available & b != 0) {
                    self.d
                        .push(Action::Announce(bit), None, race_name(bit), bit as i64);
                }
                Ok((
                    DecisionKind::AnnounceRace,
                    Rule::Mask { bytes: 8 },
                    count,
                    count,
                ))
            }
            sys::MSG_ANNOUNCE_ATTRIB => {
                let count = usize::from(self.r.u8()?);
                let available = self.r.u32()?;
                for bit in (0..32).map(|b| 1u32 << b).filter(|b| available & b != 0) {
                    let label = attribute_name(bit);
                    self.d.push(
                        Action::Announce(u64::from(bit)),
                        None,
                        label,
                        i64::from(bit),
                    );
                }
                let rule = Rule::Mask { bytes: 4 };
                Ok((DecisionKind::AnnounceAttribute, rule, count, count))
            }
            sys::MSG_ANNOUNCE_CARD => self.announce_card(known),
            sys::MSG_ANNOUNCE_NUMBER => {
                let n = self.r.count8(8)?;
                for i in 0..n {
                    let v = self.r.u64()?;
                    self.d
                        .push(Action::Announce(v), None, v.to_string(), i as i64);
                }
                Ok((DecisionKind::AnnounceNumber, Rule::Single, 1, 1))
            }
            sys::MSG_ROCK_PAPER_SCISSORS => {
                for (hand, label) in [(1, "Rock"), (2, "Paper"), (3, "Scissors")] {
                    self.d
                        .push(Action::Announce(hand), None, label.to_string(), hand as i64);
                }
                Ok((DecisionKind::RockPaperScissors, Rule::Single, 1, 1))
            }
            other => bail!("message {other} is not a decision"),
        }
    }

    fn idle(&mut self) -> Result<Parsed> {
        let lists: [(Action, Loc, &str); 5] = [
            (Action::Summon, Loc::Seq32, "Normal Summon"),
            (Action::SpecialSummon, Loc::Seq32, "Special Summon"),
            (Action::Reposition, Loc::Seq8, "Change position of"),
            (Action::SetMonster, Loc::Seq32, "Set"),
            (Action::SetSpellTrap, Loc::Seq32, "Set"),
        ];
        for (t, (action, loc, verb)) in lists.into_iter().enumerate() {
            let n = self.r.count(7)?;
            for s in 0..n {
                let c = self.card(loc)?;
                let label = format!("{verb} {}", self.card_label(&c));
                self.d
                    .push(action.clone(), Some(c), label, idle_value(t, s));
            }
        }
        let n = self.r.count(19)?;
        for s in 0..n {
            let c = self.card(Loc::Seq32)?;
            let desc = self.r.u64()?;
            self.r.u8()?; // client mode
            let label = self.effect_label("Activate", &c, desc);
            self.d
                .push(Action::Activate, Some(c), label, idle_value(5, s));
        }
        if self.r.u8()? != 0 {
            let label = "Go to Battle Phase".to_string();
            self.d.push(Action::ToBattlePhase, None, label, 6);
        }
        if self.r.u8()? != 0 {
            self.d
                .push(Action::ToEndPhase, None, "End turn".to_string(), 7);
        }
        self.r.u8()?; // can shuffle hand: never offered, it changes nothing
        Ok((DecisionKind::IdleCommand, Rule::Single, 1, 1))
    }

    fn battle(&mut self) -> Result<Parsed> {
        let n = self.r.count(19)?;
        for s in 0..n {
            let c = self.card(Loc::Seq32)?;
            let desc = self.r.u64()?;
            self.r.u8()?; // client mode
            let label = self.effect_label("Activate", &c, desc);
            self.d
                .push(Action::Activate, Some(c), label, idle_value(0, s));
        }
        let n = self.r.count(8)?;
        for s in 0..n {
            let c = self.card(Loc::Seq8)?;
            let direct = self.r.u8()? != 0;
            let mut label = format!("Attack with {}", self.card_label(&c));
            if direct {
                label.push_str(", can attack directly");
            }
            self.d
                .push(Action::Attack, Some(c), label, idle_value(1, s));
        }
        if self.r.u8()? != 0 {
            let label = "Go to Main Phase 2".to_string();
            self.d.push(Action::ToMainPhase2, None, label, 2);
        }
        if self.r.u8()? != 0 {
            self.d
                .push(Action::ToEndPhase, None, "End turn".to_string(), 3);
        }
        Ok((DecisionKind::BattleCommand, Rule::Single, 1, 1))
    }

    /// Reads `n` cards with `loc_info` and pushes a Pick option per card.
    fn pick_cards(&mut self, prefix: &str, with_param: bool) -> Result<Vec<u32>> {
        let n = self.r.count(CARD_INFO_SIZE)?;
        let mut params = Vec::with_capacity(n);
        for i in 0..n {
            let c = self.card(Loc::Info)?;
            let mut label = format!("{prefix}{}", self.card_label(&c));
            if with_param {
                let p = self.r.u32()?;
                label.push_str(&format!(" [value {}]", sum_value_label(p)));
                params.push(p);
            }
            self.d.push(Action::Pick, Some(c), label, i as i64);
        }
        Ok(params)
    }

    fn select_card(&mut self) -> Result<Parsed> {
        let cancel_on_empty = self.r.u8()? != 0;
        let min = self.r.u32()? as usize;
        let max = self.r.u32()? as usize;
        self.pick_cards("", false)?;
        let rule = Rule::Cards {
            cancel_on_empty,
            check: SumCheck::None,
        };
        Ok((DecisionKind::SelectCard, rule, min, max))
    }

    fn chain(&mut self) -> Result<Parsed> {
        self.r.u8()?; // spe_count
        let forced = self.r.u8()? != 0;
        self.r.u32()?; // hint timings
        self.r.u32()?;
        let n = self.r.count(23)?;
        for i in 0..n {
            let c = self.card(Loc::Info)?;
            let desc = self.r.u64()?;
            self.r.u8()?; // client mode
            let label = self.effect_label("Chain", &c, desc);
            self.d.push(Action::Chain, Some(c), label, i as i64);
        }
        if !forced {
            self.d
                .push(Action::PassChain, None, "Pass (no chain)".to_string(), -1);
        }
        Ok((DecisionKind::SelectChain, Rule::Single, 1, 1))
    }

    fn place_zones(&mut self, kind: DecisionKind) -> Result<Parsed> {
        let count = usize::from(self.r.u8()?);
        let flag = self.r.u32()?;
        for bit in 0..32u32 {
            // Bits 7 and 23 would be a Monster Zone sequence 7, which does not exist.
            if flag & (1 << bit) != 0 || bit % 16 == 7 {
                continue;
            }
            let whose = if bit >= 16 { "Opponent's" } else { "Your" };
            let seq = bit % 8;
            let label = if bit % 16 < 8 {
                format!("{whose} Monster Zone {}", seq + 1)
            } else if seq == 5 {
                format!("{whose} Field Zone")
            } else {
                format!("{whose} Spell & Trap Zone {}", seq + 1)
            };
            self.d.push(
                Action::Place { zone: 1 << bit },
                None,
                label,
                i64::from(bit),
            );
        }
        Ok((kind, Rule::Places, count, count))
    }

    fn tribute(&mut self) -> Result<Parsed> {
        let cancel_on_empty = self.r.u8()? != 0;
        let min = self.r.u32()?;
        let max = self.r.u32()? as usize;
        let n = self.r.count(11)?;
        let mut params = Vec::with_capacity(n);
        for i in 0..n {
            let c = self.card(Loc::Seq32)?;
            let release = self.r.u8()?;
            let mut label = format!("Tribute {}", self.card_label(&c));
            if release != 1 {
                label.push_str(&format!(", counts as {release}"));
            }
            self.d.push(Action::Pick, Some(c), label, i as i64);
            params.push(u32::from(release));
        }
        // Fewest cards that can reach the required release total.
        let mut sorted = params.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        let mut total = 0;
        let min_count = sorted
            .iter()
            .take_while(|&&p| {
                let short = total < min;
                total += p;
                short
            })
            .count();
        let rule = Rule::Cards {
            cancel_on_empty,
            check: SumCheck::Tribute { min, params },
        };
        Ok((DecisionKind::SelectTribute, rule, min_count, max))
    }

    fn sum(&mut self) -> Result<Parsed> {
        let at_least = self.r.u8()? != 0;
        let acc = self.r.u32()? as i32;
        let min = self.r.u32()? as usize;
        let max = self.r.u32()? as usize;
        let n = self.r.count(CARD_INFO_SIZE + 4)?;
        let mut must = Vec::with_capacity(n);
        for _ in 0..n {
            self.card(Loc::Info)?;
            must.push(self.r.u32()?);
        }
        let params = self.pick_cards("", true)?;
        let count = params.len();
        let (check, min, max) = if at_least {
            let min = usize::from(must.is_empty());
            (SumCheck::AtLeast { acc, must, params }, min, count)
        } else {
            (SumCheck::Exact { acc, must, params }, min, max)
        };
        let rule = Rule::Cards {
            cancel_on_empty: false,
            check,
        };
        Ok((DecisionKind::SelectSum, rule, min, max))
    }

    fn unselect(&mut self) -> Result<Parsed> {
        let finishable = self.r.u8()? != 0;
        let cancelable = self.r.u8()? != 0;
        self.r.u32()?; // min and max apply to the whole selection, which
        self.r.u32()?; // the engine tracks; each message picks one card.
        self.pick_cards("Select ", false)?;
        let selectable = self.d.options.len() as i64;
        let n = self.r.count(CARD_INFO_SIZE)?;
        for i in 0..n {
            let c = self.card(Loc::Info)?;
            let label = format!("Unselect {}", self.card_label(&c));
            self.d
                .push(Action::Pick, Some(c), label, selectable + i as i64);
        }
        if finishable || cancelable {
            let label = if finishable { "Finish" } else { "Cancel" };
            self.d.push(Action::Finish, None, label.to_string(), -1);
        }
        Ok((DecisionKind::SelectUnselectCard, Rule::UnselectCard, 1, 1))
    }

    fn counter(&mut self) -> Result<Parsed> {
        self.r.u16()?; // counter type
        let count = usize::from(self.r.u16()?);
        let n = self.r.count(9)?;
        for i in 0..n {
            let c = self.card(Loc::Seq8)?;
            let have = self.r.u16()?;
            for k in 0..have {
                let label = format!("Remove counter {} from {}", k + 1, self.card_label(&c));
                self.d.push(Action::Pick, Some(c), label, i as i64);
            }
        }
        Ok((
            DecisionKind::SelectCounter,
            Rule::Counter { cards: n },
            count,
            count,
        ))
    }

    fn sort(&mut self, kind: DecisionKind) -> Result<Parsed> {
        let n = self.r.count(13)?;
        for i in 0..n {
            let c = self.card(Loc::Loc32)?;
            let label = self.card_label(&c);
            self.d.push(Action::Pick, Some(c), label, i as i64);
        }
        Ok((kind, Rule::Sort, n, n))
    }

    fn announce_card(&mut self, known: &[CardId]) -> Result<Parsed> {
        let n = self.r.count8(8)?;
        let mut ops = Vec::with_capacity(n);
        for _ in 0..n {
            ops.push(self.r.u64()?);
        }
        let candidates: BTreeSet<CardId> = known
            .iter()
            .filter_map(|&id| self.db.get(id))
            .flat_map(|c| [c.id, c.base_id()])
            .collect();
        let mut ids: Vec<CardId> = candidates
            .into_iter()
            .filter(|&id| self.db.get(id).is_some_and(|c| is_declarable(c, &ops)))
            .collect();
        if ids.is_empty() {
            // Nothing in either Deck fits: offer every card the engine accepts.
            ids = self
                .db
                .iter()
                .filter(|c| is_declarable(c, &ops))
                .map(|c| c.id)
                .collect();
            ids.sort();
        }
        for id in ids {
            let label = self.name(id);
            self.d.push(
                Action::Announce(u64::from(id.0)),
                None,
                label,
                i64::from(id.0),
            );
        }
        Ok((DecisionKind::AnnounceCard, Rule::Single, 1, 1))
    }
}

/// Makes every label in a Decision distinct: options that still share a
/// label (the same effect of the same card twice, say) get " #2", " #3"...
fn disambiguate(options: &mut [DecisionOption]) {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for o in options.iter_mut() {
        let n = seen.entry(o.label.clone()).or_default();
        *n += 1;
        if *n > 1 {
            o.label = format!("{} #{n}", o.label);
        }
    }
}

/// IdleCmd / BattleCmd response: command type in the low 16 bits, the index
/// within that command's list in the high 16.
fn idle_value(t: usize, s: usize) -> i64 {
    ((s as i64) << 16) | t as i64
}

fn card_name(db: &CardDb, id: CardId) -> String {
    match db.get(id) {
        Some(c) if !c.name.is_empty() => c.name.clone(),
        _ => format!("#{}", id.0),
    }
}

/// Effect descriptions are `code << 20 | string index` for card strings and
/// small numbers for the engine's system strings.
fn desc_label(db: &CardDb, desc: u64) -> String {
    let (code, index) = (desc >> 20, desc & 0xfffff);
    if desc == 0 {
        "no description".to_string()
    } else if code != 0 && code <= u64::from(u32::MAX) {
        format!(
            "{} effect {}",
            card_name(db, CardId(code as u32)),
            index + 1
        )
    } else {
        format!("system string {desc}")
    }
}

fn sum_value_label(p: u32) -> String {
    let (o1, o2) = (p & 0xffff, p >> 16);
    if o2 != 0 && o2 != o1 {
        format!("{o1} or {o2}")
    } else {
        o1.to_string()
    }
}

const RACES: [&str; 32] = [
    "Warrior",
    "Spellcaster",
    "Fairy",
    "Fiend",
    "Zombie",
    "Machine",
    "Aqua",
    "Pyro",
    "Rock",
    "Winged Beast",
    "Plant",
    "Insect",
    "Thunder",
    "Dragon",
    "Beast",
    "Beast-Warrior",
    "Dinosaur",
    "Fish",
    "Sea Serpent",
    "Reptile",
    "Psychic",
    "Divine-Beast",
    "Creator God",
    "Wyrm",
    "Cyberse",
    "Illusion",
    "Cyborg",
    "Magical Knight",
    "High Dragon",
    "Omega Psychic",
    "Celestial Warrior",
    "Galaxy",
];

fn race_name(bit: u64) -> String {
    let i = bit.trailing_zeros() as usize;
    match RACES.get(i) {
        Some(name) => name.to_string(),
        None if bit == 0x4000_0000_0000_0000 => "Yokai".to_string(),
        None => format!("race {bit:#x}"),
    }
}

fn attribute_name(bit: u32) -> String {
    const NAMES: [&str; 7] = ["EARTH", "WATER", "FIRE", "WIND", "LIGHT", "DARK", "DIVINE"];
    match NAMES.get(bit.trailing_zeros() as usize) {
        Some(name) => name.to_string(),
        None => format!("attribute {bit:#x}"),
    }
}

const OPCODE_ADD: u64 = 0x4000000000000000;
const OPCODE_SUB: u64 = 0x4000000100000000;
const OPCODE_MUL: u64 = 0x4000000200000000;
const OPCODE_DIV: u64 = 0x4000000300000000;
const OPCODE_AND: u64 = 0x4000000400000000;
const OPCODE_OR: u64 = 0x4000000500000000;
const OPCODE_NEG: u64 = 0x4000000600000000;
const OPCODE_NOT: u64 = 0x4000000700000000;
const OPCODE_BAND: u64 = 0x4000000800000000;
const OPCODE_BOR: u64 = 0x4000000900000000;
const OPCODE_BNOT: u64 = 0x4000001000000000;
const OPCODE_BXOR: u64 = 0x4000001100000000;
const OPCODE_LSHIFT: u64 = 0x4000001200000000;
const OPCODE_RSHIFT: u64 = 0x4000001300000000;
const OPCODE_ALLOW_ALIASES: u64 = 0x4000001400000000;
const OPCODE_ALLOW_TOKENS: u64 = 0x4000001500000000;
const OPCODE_ISCODE: u64 = 0x4000010000000000;
const OPCODE_ISSETCARD: u64 = 0x4000010100000000;
const OPCODE_ISTYPE: u64 = 0x4000010200000000;
const OPCODE_ISRACE: u64 = 0x4000010300000000;
const OPCODE_ISATTRIBUTE: u64 = 0x4000010400000000;
const OPCODE_GETCODE: u64 = 0x4000010500000000;
const OPCODE_GETTYPE: u64 = 0x4000010700000000;
const OPCODE_GETRACE: u64 = 0x4000010800000000;
const OPCODE_GETATTRIBUTE: u64 = 0x4000010900000000;

const CARD_MARINE_DOLPHIN: u32 = 78734254;
const CARD_TWINKLE_MOSS: u32 = 13857930;

/// `is_declarable` from playerop.cpp: runs the announce filter program
/// against a card.
fn is_declarable(card: &Card, ops: &[u64]) -> bool {
    let mut stack: Vec<i64> = Vec::new();
    let (mut alias, mut token) = (false, false);
    let code = i64::from(card.id.0);
    for &op in ops {
        let binary = |stack: &mut Vec<i64>, f: fn(i64, i64) -> Option<i64>| -> bool {
            if stack.len() >= 2 {
                let rhs = stack.pop().unwrap();
                let lhs = stack.pop().unwrap();
                match f(lhs, rhs) {
                    Some(v) => stack.push(v),
                    None => return false,
                }
            }
            true
        };
        let unary = |stack: &mut Vec<i64>, f: &dyn Fn(i64) -> i64| {
            if let Some(v) = stack.pop() {
                stack.push(f(v));
            }
        };
        let ok = match op {
            OPCODE_ADD => binary(&mut stack, |a, b| Some(a.wrapping_add(b))),
            OPCODE_SUB => binary(&mut stack, |a, b| Some(a.wrapping_sub(b))),
            OPCODE_MUL => binary(&mut stack, |a, b| Some(a.wrapping_mul(b))),
            OPCODE_DIV => binary(&mut stack, |a, b| a.checked_div(b)),
            OPCODE_AND => binary(&mut stack, |a, b| Some(i64::from(a != 0 && b != 0))),
            OPCODE_OR => binary(&mut stack, |a, b| Some(i64::from(a != 0 || b != 0))),
            OPCODE_BAND => binary(&mut stack, |a, b| Some(a & b)),
            OPCODE_BOR => binary(&mut stack, |a, b| Some(a | b)),
            OPCODE_BXOR => binary(&mut stack, |a, b| Some(a ^ b)),
            OPCODE_LSHIFT => binary(&mut stack, |a, b| Some(a.wrapping_shl(b as u32))),
            OPCODE_RSHIFT => binary(&mut stack, |a, b| Some(a.wrapping_shr(b as u32))),
            OPCODE_NEG => {
                unary(&mut stack, &|v| v.wrapping_neg());
                true
            }
            OPCODE_NOT => {
                unary(&mut stack, &|v| i64::from(v == 0));
                true
            }
            OPCODE_BNOT => {
                unary(&mut stack, &|v| !v);
                true
            }
            OPCODE_ISCODE => {
                unary(&mut stack, &|v| i64::from(card.id.0 == v as u32));
                true
            }
            OPCODE_ISTYPE => {
                unary(&mut stack, &|v| i64::from(card.kind) & v);
                true
            }
            OPCODE_ISRACE => {
                unary(&mut stack, &|v| card.race as i64 & v);
                true
            }
            OPCODE_ISATTRIBUTE => {
                unary(&mut stack, &|v| i64::from(card.attribute) & v);
                true
            }
            OPCODE_GETCODE => {
                stack.push(code);
                true
            }
            OPCODE_GETTYPE => {
                stack.push(i64::from(card.kind));
                true
            }
            OPCODE_GETRACE => {
                stack.push(card.race as i64);
                true
            }
            OPCODE_GETATTRIBUTE => {
                stack.push(i64::from(card.attribute));
                true
            }
            OPCODE_ISSETCARD => {
                unary(&mut stack, &|v| {
                    let set = v as i32;
                    let (settype, subtype) = ((set & 0xfff) as u16, (set & 0xf000) as u16);
                    i64::from(
                        card.setcodes
                            .iter()
                            .any(|&sc| sc & 0xfff == settype && sc & 0xf000 & subtype == subtype),
                    )
                });
                true
            }
            OPCODE_ALLOW_ALIASES => {
                alias = true;
                true
            }
            OPCODE_ALLOW_TOKENS => {
                token = true;
                true
            }
            other => {
                stack.push(other as i64);
                true
            }
        };
        if !ok {
            return false;
        }
    }
    if stack.len() != 1 || stack[0] == 0 {
        return false;
    }
    const MONSTER_TOKEN: u32 = sys::TYPE_MONSTER | sys::TYPE_TOKEN;
    card.id.0 == CARD_MARINE_DOLPHIN
        || card.id.0 == CARD_TWINKLE_MOSS
        || ((alias || card.alias.is_none())
            && (token || card.kind & MONSTER_TOKEN != MONSTER_TOKEN))
}
