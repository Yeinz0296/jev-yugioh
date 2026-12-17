//! The single file holding all Jev question wording, state serialization
//! (including hidden-information filtering), chunking, and probability parsing.

use super::{worst_case_tokens, JevRequest, JevResponse};
use crate::data::cards::{CardDb, CardId};
use crate::engine::board::{CardState, Side};
use crate::engine::decision::{Action, CardRef, DecisionKind};
use crate::engine::labels;
use crate::pilot::DecisionView;
use anyhow::{bail, Result};
use ocg_sys as sys;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Maximum criteria entries allowed in one Jev Choice question.
pub const MAX_CHOICE_OPTIONS: usize = 255;

/// Maximum questions allowed in a single Jev request (Laya limit).
pub const MAX_QUESTIONS_PER_REQUEST: usize = 64;

/// Synthetic last Choice key added when an optional single-pick has `min == 0`.
pub const DO_NOTHING_KEY: &str = "Do nothing";

/// Conservative worst-case token caps leaving headroom below Jev's 64k / 32k limits.
const REQUEST_TOKEN_LIMIT: u64 = 60_000;
const QUESTION_TOKEN_LIMIT: u64 = 30_000;

const EMPTY_RECALL: Recall = Recall {
    graves: false,
    banished: false,
    my_deck: false,
};

const DO_NOTHING_NOTE: &str = "Skip or cancel this optional selection";
const CHOICE_QUESTION_TEMPLATE: &str =
    "You are {you} in a Yu-Gi-Oh duel. Which option is the best play right now?";
const NOUL_QUESTION_TEMPLATE: &str = "Should you choose {label} as part of this selection?";
const NOUL_SELECT_TEMPLATE: &str =
    "choose between {min} and {max} of the options in `selection_options`";

/// Short clarifying descriptions attached to control actions in Choice criteria.
/// All other options carry `null` descriptions.
const ACTION_NOTES: &[(Action, &str)] = &[
    (
        Action::PassChain,
        "Let the chain resolve without responding",
    ),
    (
        Action::ToBattlePhase,
        "Move from Main Phase 1 to the Battle Phase to attack",
    ),
    (
        Action::ToMainPhase2,
        "Leave the Battle Phase and continue in Main Phase 2",
    ),
    (
        Action::ToEndPhase,
        "End your turn and pass play to the opponent",
    ),
    (
        Action::Finish,
        "Stop selecting cards and confirm your current selection",
    ),
];

/// Which memory sections of the board state are included for one Decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recall {
    pub graves: bool,
    pub banished: bool,
    pub my_deck: bool,
}

impl Recall {
    pub const FULL: Recall = Recall {
        graves: true,
        banished: true,
        my_deck: true,
    };
}

impl Default for Recall {
    fn default() -> Self {
        Recall::FULL
    }
}

/// How a single Decision maps onto Jev request(s).
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    One(JevRequest),
    Chunked {
        first: JevRequest,
        chunks: Vec<Vec<usize>>,
    },
    Many(JevRequest),
    Skip,
}

fn you_label(me: u8) -> String {
    format!("player {me}")
}

fn phase_name(phase: u32) -> &'static str {
    match phase {
        0 => "Start",
        0x01 => "Draw Phase",
        0x02 => "Standby Phase",
        0x04 => "Main Phase 1",
        0x08 => "Battle Phase (Start Step)",
        0x10 => "Battle Phase (Battle Step)",
        0x20 => "Damage Step",
        0x40 => "Damage Calculation",
        0x80 => "Battle Phase (End Step)",
        0x100 => "Main Phase 2",
        0x200 => "End Phase",
        _ => "Unknown Phase",
    }
}

fn kind_focus(kind: DecisionKind) -> &'static str {
    match kind {
        DecisionKind::IdleCommand => "Main Phase action",
        DecisionKind::BattleCommand => "Battle Phase action",
        DecisionKind::EffectYesNo => "Optional card effect",
        DecisionKind::YesNo => "Yes/No decision",
        DecisionKind::Option => "Choose an effect option",
        DecisionKind::SelectCard => "Select card(s)",
        DecisionKind::SelectChain => "Chain response",
        DecisionKind::SelectPlace => "Choose a zone",
        DecisionKind::SelectPosition => "Choose battle position",
        DecisionKind::SelectTribute => "Select monster(s) to Tribute",
        DecisionKind::SelectSum => "Select cards matching the required total",
        DecisionKind::SelectUnselectCard => "Select or unselect a card",
        DecisionKind::SelectCounter => "Remove counter(s)",
        DecisionKind::SortChain => "Order Chain links",
        DecisionKind::SortCard => "Order cards",
        DecisionKind::SelectDisfield => "Choose a zone",
        DecisionKind::AnnounceRace => "Declare a Monster Type",
        DecisionKind::AnnounceAttribute => "Declare an Attribute",
        DecisionKind::AnnounceCard => "Declare a card name",
        DecisionKind::AnnounceNumber => "Declare a number",
        DecisionKind::RockPaperScissors => "Rock Paper Scissors",
    }
}

fn focus_text(view: &DecisionView<'_>) -> String {
    match view.prompt {
        Some(p) => p.to_string(),
        None => kind_focus(view.decision.kind).to_string(),
    }
}

fn action_note(action: &Action) -> Option<&'static str> {
    ACTION_NOTES
        .iter()
        .find(|(a, _)| a == action)
        .map(|&(_, note)| note)
}

fn field_entries(side: &Side, db: &CardDb, hide_non_public: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let zones = [
        (sys::LOCATION_MZONE, &side.monsters),
        (sys::LOCATION_SZONE, &side.spells),
    ];
    for (loc, slots) in zones {
        for (seq, slot) in slots.iter().enumerate() {
            let Some(card) = slot else {
                continue;
            };
            let is_facedown = (card.position & sys::POS_FACEDOWN) != 0;
            let pendulum = !(hide_non_public && !card.public)
                && !is_facedown
                && labels::is_pendulum_card(db, card.id);
            let zone = labels::zone_name(loc, seq as u32, pendulum);
            if hide_non_public && !card.public {
                out.push(json!({
                    "zone": zone,
                    "name": "face-down card",
                }));
            } else {
                out.push(json!({
                    "zone": zone,
                    "name": labels::card_name(db, card.id),
                    "position": labels::position_name(card.position),
                    "atk": card.attack,
                    "def": card.defense,
                    "materials": card.materials,
                }));
            }
        }
    }
    out
}

fn card_names(slots: &[Option<CardState>], db: &CardDb) -> Vec<String> {
    slots
        .iter()
        .flatten()
        .map(|c| labels::card_name(db, c.id))
        .collect()
}

fn public_card_names(slots: &[Option<CardState>], db: &CardDb) -> Vec<String> {
    slots
        .iter()
        .flatten()
        .filter(|c| c.public)
        .map(|c| labels::card_name(db, c.id))
        .collect()
}

fn sorted_deck_counts(slots: &[Option<CardState>], db: &CardDb) -> Vec<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for card in slots.iter().flatten() {
        *counts.entry(labels::card_name(db, card.id)).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(name, n)| format!("{name} x{n}"))
        .collect()
}

/// Checks whether a card referenced by an option is visible to `me` (never leak
/// hidden opponent cards into `state.cards`).
fn is_visible_option_card(me: u8, c: &CardRef, opp_side: &Side) -> bool {
    if c.id == CardId(0) {
        return false;
    }
    if c.controller == me {
        return true;
    }
    let base_loc = c.location & !sys::LOCATION_OVERLAY;
    let seq = c.sequence as usize;
    match base_loc {
        sys::LOCATION_GRAVE => true,
        sys::LOCATION_MZONE => opp_side
            .monsters
            .get(seq)
            .and_then(|s| s.as_ref())
            .is_none_or(|s| s.public),
        sys::LOCATION_SZONE => opp_side
            .spells
            .get(seq)
            .and_then(|s| s.as_ref())
            .is_none_or(|s| s.public),
        sys::LOCATION_REMOVED => opp_side
            .banished
            .get(seq)
            .and_then(|s| s.as_ref())
            .is_none_or(|s| s.public),
        sys::LOCATION_HAND => opp_side
            .hand
            .get(seq)
            .and_then(|s| s.as_ref())
            .is_some_and(|s| s.public),
        sys::LOCATION_DECK | sys::LOCATION_EXTRA => false,
        _ => true,
    }
}

/// Builds the hidden-information-filtered JSON `state` sent to Jev.
pub fn state(view: &DecisionView<'_>, db: &CardDb, recall: Recall) -> Value {
    let me = usize::from(view.me);
    let opp = 1 - me;
    let my_side = &view.board.players[me];
    let opp_side = &view.board.players[opp];

    let mut obj = Map::new();
    obj.insert("you".into(), json!(you_label(view.me)));
    obj.insert("turn".into(), json!(view.turn));
    obj.insert("phase".into(), json!(phase_name(view.phase)));
    obj.insert("your_lp".into(), json!(view.life_points[me]));
    obj.insert("opponent_lp".into(), json!(view.life_points[opp]));
    obj.insert("your_hand".into(), json!(card_names(&my_side.hand, db)));
    obj.insert(
        "your_field".into(),
        json!(field_entries(my_side, db, false)),
    );
    obj.insert(
        "opponent_field".into(),
        json!(field_entries(opp_side, db, true)),
    );
    obj.insert(
        "opponent_hand_count".into(),
        json!(opp_side.hand.iter().flatten().count()),
    );

    if recall.graves {
        obj.insert(
            "your_graveyard".into(),
            json!(card_names(&my_side.grave, db)),
        );
        obj.insert(
            "opponent_graveyard".into(),
            json!(card_names(&opp_side.grave, db)),
        );
    }

    if recall.banished {
        obj.insert(
            "banished".into(),
            json!({
                "yours": public_card_names(&my_side.banished, db),
                "opponent": public_card_names(&opp_side.banished, db),
            }),
        );
    }

    if recall.my_deck {
        obj.insert(
            "your_deck".into(),
            json!(sorted_deck_counts(&my_side.deck, db)),
        );
    }
    obj.insert(
        "your_deck_count".into(),
        json!(my_side.deck.iter().flatten().count()),
    );
    obj.insert(
        "opponent_deck_count".into(),
        json!(opp_side.deck.iter().flatten().count()),
    );
    obj.insert("your_extra".into(), json!(card_names(&my_side.extra, db)));
    obj.insert(
        "opponent_extra_count".into(),
        json!(opp_side.extra.iter().flatten().count()),
    );

    let mut cards_map: BTreeMap<String, String> = BTreeMap::new();
    for opt in &view.decision.options {
        let Some(c) = &opt.card else {
            continue;
        };
        if !is_visible_option_card(view.me, c, opp_side) {
            continue;
        }
        if let Some(card) = db.get(c.id) {
            if !card.name.is_empty() {
                cards_map
                    .entry(card.name.clone())
                    .or_insert_with(|| card.text.clone());
            }
        }
    }
    let cards_json: Map<String, Value> = cards_map
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    obj.insert("cards".into(), Value::Object(cards_json));

    if let Some(prompt) = view.prompt {
        obj.insert("prompt".into(), json!(prompt));
    }

    Value::Object(obj)
}

fn choice_question(view: &DecisionView<'_>, indices: &[usize], include_do_nothing: bool) -> Value {
    let mut criteria = Map::new();
    for &idx in indices {
        let opt = &view.decision.options[idx];
        let note = action_note(&opt.action)
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null);
        criteria.insert(opt.label.clone(), note);
    }
    if include_do_nothing {
        criteria.insert(
            DO_NOTHING_KEY.to_string(),
            Value::String(DO_NOTHING_NOTE.to_string()),
        );
    }
    let question = CHOICE_QUESTION_TEMPLATE.replace("{you}", &you_label(view.me));
    json!({
        "type": "choice",
        "instructions": {
            "question": question,
            "focus": focus_text(view),
        },
        "criteria": criteria,
    })
}

fn fits_limits(req: &JevRequest) -> bool {
    if req.questions.len() > MAX_QUESTIONS_PER_REQUEST {
        return false;
    }
    let total = worst_case_tokens(req);
    if total > REQUEST_TOKEN_LIMIT {
        return false;
    }
    if req.questions.len() == 1 {
        return total <= QUESTION_TOKEN_LIMIT;
    }
    for (qid, qval) in &req.questions {
        let mut single_q = Map::new();
        single_q.insert(qid.clone(), qval.clone());
        let single = JevRequest {
            state: req.state.clone(),
            questions: single_q,
        };
        if worst_case_tokens(&single) > QUESTION_TOKEN_LIMIT {
            return false;
        }
    }
    true
}

fn plan_request(p: &Plan) -> Option<&JevRequest> {
    match p {
        Plan::One(req) | Plan::Many(req) => Some(req),
        Plan::Chunked { first, .. } => Some(first),
        Plan::Skip => None,
    }
}

fn build_plan(view: &DecisionView<'_>, db: &CardDb, recall: Recall, order: &[usize]) -> Plan {
    if matches!(
        view.decision.kind,
        DecisionKind::SortChain | DecisionKind::SortCard | DecisionKind::RockPaperScissors
    ) {
        return Plan::Skip;
    }

    let mut st = state(view, db, recall);

    if view.decision.max > 1 {
        let mut questions = Map::new();
        let focus = focus_text(view);
        let select = NOUL_SELECT_TEMPLATE
            .replace("{min}", &view.decision.min.to_string())
            .replace("{max}", &view.decision.max.to_string());
        let options: Vec<&str> = order
            .iter()
            .map(|&idx| view.decision.options[idx].label.as_str())
            .collect();
        if let Value::Object(ref mut map) = st {
            map.insert("selection_options".into(), json!(options));
        }
        for &idx in order {
            let opt = &view.decision.options[idx];
            let question = NOUL_QUESTION_TEMPLATE.replace("{label}", &opt.label);
            questions.insert(
                format!("o{idx}"),
                json!({
                    "type": "noul",
                    "instructions": {
                        "question": question,
                        "focus": focus,
                        "select": select,
                    },
                }),
            );
        }
        return Plan::Many(JevRequest {
            state: st,
            questions,
        });
    }

    let optional = view.decision.min == 0;
    let total_entries = order.len() + usize::from(optional);
    if total_entries <= MAX_CHOICE_OPTIONS {
        let mut questions = Map::new();
        questions.insert("pick".into(), choice_question(view, order, optional));
        return Plan::One(JevRequest {
            state: st,
            questions,
        });
    }

    let chunks: Vec<Vec<usize>> = order
        .chunks(MAX_CHOICE_OPTIONS)
        .map(|c| c.to_vec())
        .collect();
    let mut questions = Map::new();
    for (ci, chunk) in chunks.iter().enumerate() {
        questions.insert(format!("pick{ci}"), choice_question(view, chunk, false));
    }
    Plan::Chunked {
        first: JevRequest {
            state: st,
            questions,
        },
        chunks,
    }
}

/// Plans how to ask Jev about `view`, ordering options according to `order`.
/// Enforces [`MAX_QUESTIONS_PER_REQUEST`] (64) and conservative token limits
/// (60k per request, 30k per question): if exceeded, drops memory sections
/// (`Recall` all false); if still over any limit, returns [`Plan::Skip`].
pub fn plan(view: &DecisionView<'_>, db: &CardDb, recall: Recall, order: &[usize]) -> Plan {
    let built = build_plan(view, db, recall, order);
    if plan_request(&built).is_none_or(fits_limits) {
        return built;
    }
    if recall != EMPTY_RECALL {
        let trimmed = build_plan(view, db, EMPTY_RECALL, order);
        if plan_request(&trimmed).is_none_or(fits_limits) {
            return trimmed;
        }
    }
    Plan::Skip
}

/// Builds the second Choice request over chunk `winners` from a `Plan::Chunked` call.
pub fn final_request(
    view: &DecisionView<'_>,
    db: &CardDb,
    recall: Recall,
    winners: &[usize],
) -> JevRequest {
    let optional = view.decision.min == 0;
    let limit = MAX_CHOICE_OPTIONS - usize::from(optional);
    let capped = &winners[..winners.len().min(limit)];
    let mut questions = Map::new();
    questions.insert("pick".into(), choice_question(view, capped, optional));
    JevRequest {
        state: state(view, db, recall),
        questions,
    }
}

/// Extracts Choice probabilities aligned to `keys`. Missing keys get `0.0` and
/// the vector is renormalized to sum to 1.0. Errors if the answer is missing.
pub fn choice_probs(resp: &JevResponse, id: &str, keys: &[String]) -> Result<Vec<f64>> {
    let Some(ans) = resp.answers.get(id) else {
        bail!("missing Jev answer for '{id}'");
    };
    let Some(probs) = ans.get("probabilities").and_then(Value::as_object) else {
        bail!("missing 'probabilities' in Jev answer '{id}'");
    };
    let mut out: Vec<f64> = keys
        .iter()
        .map(|k| {
            let v = probs.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            if v.is_finite() && v > 0.0 {
                v
            } else {
                0.0
            }
        })
        .collect();
    let sum: f64 = out.iter().sum();
    if sum > 0.0 {
        for p in &mut out {
            *p /= sum;
        }
    } else if !out.is_empty() {
        let uniform = 1.0 / out.len() as f64;
        out.fill(uniform);
    }
    Ok(out)
}

/// Extracts Noul probabilities for `"o0"`..`"o{n-1}"`.
pub fn noul_probs(resp: &JevResponse, n: usize) -> Result<Vec<f64>> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let id = format!("o{i}");
        let Some(ans) = resp.answers.get(&id) else {
            bail!("missing Jev noul answer '{id}'");
        };
        let Some(p) = ans.get("noul").and_then(Value::as_f64) else {
            bail!("missing numeric 'noul' in Jev answer '{id}'");
        };
        if !p.is_finite() {
            bail!("non-finite 'noul' value in Jev answer '{id}'");
        }
        out.push(p.clamp(0.0, 1.0));
    }
    Ok(out)
}
