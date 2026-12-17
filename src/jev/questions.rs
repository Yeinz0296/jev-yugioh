//! The single file holding all Jev question wording, state serialization
//! (including hidden-information filtering), chunking, and probability parsing.

use super::{worst_case_tokens, JevApi, JevRequest, JevResponse};
use crate::data::cards::{CardDb, CardId};
use crate::engine::board::{CardState, Side};
use crate::engine::decision::{Action, CardRef, DecisionKind};
use crate::engine::labels;
use crate::pilot::DecisionView;
use anyhow::{bail, Result};
use ocg_sys as sys;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Maximum criteria entries allowed in one Jev Choice question.
pub const MAX_CHOICE_OPTIONS: usize = 255;

/// Maximum questions allowed in a single Jev request (Laya limit).
pub const MAX_QUESTIONS_PER_REQUEST: usize = 64;

/// Maximum Noul questions sent in a single Jev request. Multi-selects with more
/// than this many options use the two-call shortlist-then-score plan.
pub const MAX_NOULS_PER_REQUEST: usize = 20;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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

/// One request/response exchange made against [`JevApi`].
#[derive(Debug, Clone, PartialEq)]
pub struct JevCallRecord {
    pub request: JevRequest,
    pub response: JevResponse,
}

/// Parsed probability output returned by [`query_decision`].
#[derive(Debug, Clone, PartialEq)]
pub enum ScoredOptions {
    /// Probabilities aligned to `indices`, plus an optional trailing [`DO_NOTHING_KEY`]
    /// entry when `optional` is true.
    Choice {
        indices: Vec<usize>,
        probs: Vec<f64>,
        optional: bool,
    },
    /// Independent selection probabilities aligned to engine option indices `0..n`.
    Multi {
        probs: Vec<f64>,
    },
    Skipped,
}

/// Full outcome of executing a Decision's Jev query plan (0..N calls).
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub scored: ScoredOptions,
    /// `"one" | "chunked" | "many" | "many_shortlist" | "skip"`.
    pub plan: &'static str,
    pub calls: Vec<JevCallRecord>,
    pub total_tokens: u64,
}

/// Internal plan mapping a single Decision onto Jev request(s).
enum Plan {
    One(JevRequest),
    Chunked {
        first: JevRequest,
        chunks: Vec<Vec<usize>>,
    },
    Many(JevRequest),
    ManyShortlist {
        first: JevRequest,
        chunks: Vec<Vec<usize>>,
    },
    Skip,
}

fn you_label(me: u8) -> String {
    format!("player {me}")
}

/// Human-readable Yu-Gi-Oh phase label for an engine `PHASE_*` bitmask.
pub fn phase_name(phase: u32) -> &'static str {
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
        Plan::Chunked { first, .. } | Plan::ManyShortlist { first, .. } => Some(first),
        Plan::Skip => None,
    }
}

fn build_noul_request(
    view: &DecisionView<'_>,
    db: &CardDb,
    recall: Recall,
    indices: &[usize],
) -> JevRequest {
    let mut st = state(view, db, recall);
    let mut questions = Map::new();
    let focus = focus_text(view);
    let select = NOUL_SELECT_TEMPLATE
        .replace("{min}", &view.decision.min.to_string())
        .replace("{max}", &view.decision.max.to_string());
    let options: Vec<&str> = indices
        .iter()
        .map(|&idx| view.decision.options[idx].label.as_str())
        .collect();
    if let Value::Object(ref mut map) = st {
        map.insert("selection_options".into(), json!(options));
    }
    for &idx in indices {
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
    JevRequest {
        state: st,
        questions,
    }
}

fn build_plan(view: &DecisionView<'_>, db: &CardDb, recall: Recall, order: &[usize]) -> Plan {
    if matches!(
        view.decision.kind,
        DecisionKind::SortChain | DecisionKind::SortCard | DecisionKind::RockPaperScissors
    ) {
        return Plan::Skip;
    }

    if view.decision.max > 1 {
        if order.len() <= MAX_NOULS_PER_REQUEST {
            return Plan::Many(build_noul_request(view, db, recall, order));
        }
        // Fallback when `min` exceeds the shortlist cap: a 20-option shortlist can
        // never satisfy `min`, so skip Jev with zero calls (GreedyPilot fallback).
        if view.decision.min > MAX_NOULS_PER_REQUEST {
            return Plan::Skip;
        }
        let st = state(view, db, recall);
        let chunks: Vec<Vec<usize>> = order
            .chunks(MAX_NOULS_PER_REQUEST)
            .map(|c| c.to_vec())
            .collect();
        let mut questions = Map::new();
        for (ci, chunk) in chunks.iter().enumerate() {
            questions.insert(format!("pick{ci}"), choice_question(view, chunk, false));
        }
        return Plan::ManyShortlist {
            first: JevRequest {
                state: st,
                questions,
            },
            chunks,
        };
    }

    let st = state(view, db, recall);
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

fn fit_with_recall(
    build: impl Fn(Recall) -> JevRequest,
    recall: Recall,
) -> Option<(JevRequest, Recall)> {
    let req = build(recall);
    if fits_limits(&req) {
        return Some((req, recall));
    }
    if recall != EMPTY_RECALL {
        let trimmed = build(EMPTY_RECALL);
        if fits_limits(&trimmed) {
            return Some((trimmed, EMPTY_RECALL));
        }
    }
    None
}

fn plan(view: &DecisionView<'_>, db: &CardDb, recall: Recall, order: &[usize]) -> (Plan, Recall) {
    let built = build_plan(view, db, recall, order);
    if plan_request(&built).is_none_or(fits_limits) {
        return (built, recall);
    }
    if recall != EMPTY_RECALL {
        let trimmed = build_plan(view, db, EMPTY_RECALL, order);
        if plan_request(&trimmed).is_none_or(fits_limits) {
            return (trimmed, EMPTY_RECALL);
        }
    }
    (Plan::Skip, EMPTY_RECALL)
}

fn choice_keys(view: &DecisionView<'_>, indices: &[usize], optional: bool) -> Vec<String> {
    let mut keys: Vec<String> = indices
        .iter()
        .map(|&idx| view.decision.options[idx].label.clone())
        .collect();
    if optional {
        keys.push(DO_NOTHING_KEY.to_string());
    }
    keys
}

fn argmax(probs: &[f64]) -> usize {
    let mut best_i = 0;
    let mut best_v = f64::NEG_INFINITY;
    for (i, &p) in probs.iter().enumerate() {
        if p > best_v {
            best_v = p;
            best_i = i;
        }
    }
    best_i
}

fn final_request(
    view: &DecisionView<'_>,
    db: &CardDb,
    recall: Recall,
    capped: &[usize],
    optional: bool,
) -> JevRequest {
    let mut questions = Map::new();
    questions.insert("pick".into(), choice_question(view, capped, optional));
    JevRequest {
        state: state(view, db, recall),
        questions,
    }
}

fn finish_chunked_with<A: JevApi + ?Sized>(
    api: &mut A,
    call1: JevCallRecord,
    build_second: impl Fn(Recall) -> JevRequest,
    effective_recall: Recall,
    view: &DecisionView<'_>,
    capped: &[usize],
    optional: bool,
) -> Result<QueryResult> {
    let tokens1 = call1.response.input_tokens;
    let Some((second, _)) = fit_with_recall(build_second, effective_recall) else {
        return Ok(QueryResult {
            scored: ScoredOptions::Skipped,
            plan: "skip",
            calls: vec![call1],
            total_tokens: tokens1,
        });
    };
    let resp2 = api.ask(&second)?;
    let total_tokens = tokens1.saturating_add(resp2.input_tokens);
    let keys = choice_keys(view, capped, optional);
    let probs = choice_probs(&resp2, "pick", &keys)?;
    Ok(QueryResult {
        scored: ScoredOptions::Choice {
            indices: capped.to_vec(),
            probs,
            optional,
        },
        plan: "chunked",
        calls: vec![
            call1,
            JevCallRecord {
                request: second,
                response: resp2,
            },
        ],
        total_tokens,
    })
}

fn select_shortlist(ranked_chunks: &[Vec<usize>], min: usize) -> Vec<usize> {
    if ranked_chunks.is_empty() {
        return Vec::new();
    }
    let per_chunk = MAX_NOULS_PER_REQUEST.div_ceil(ranked_chunks.len());
    let mut taken = vec![0usize; ranked_chunks.len()];
    let mut shortlist = Vec::with_capacity(MAX_NOULS_PER_REQUEST);

    for (ci, ranked) in ranked_chunks.iter().enumerate() {
        let remaining_cap = MAX_NOULS_PER_REQUEST.saturating_sub(shortlist.len());
        let take = per_chunk.min(ranked.len()).min(remaining_cap);
        shortlist.extend_from_slice(&ranked[..take]);
        taken[ci] = take;
        if shortlist.len() >= MAX_NOULS_PER_REQUEST {
            break;
        }
    }

    // Fallback when a short tail chunk leaves the pass-1 shortlist below `min`:
    // top up round-robin from chunks with remaining options until `min` is met.
    let target = min.min(MAX_NOULS_PER_REQUEST);
    while shortlist.len() < target {
        let mut added_any = false;
        for (ci, ranked) in ranked_chunks.iter().enumerate() {
            if shortlist.len() >= target {
                break;
            }
            if taken[ci] < ranked.len() {
                shortlist.push(ranked[taken[ci]]);
                taken[ci] += 1;
                added_any = true;
            }
        }
        if !added_any {
            break;
        }
    }

    shortlist
}

fn finish_many_shortlist_with<A: JevApi + ?Sized>(
    api: &mut A,
    call1: JevCallRecord,
    build_second: impl Fn(Recall) -> JevRequest,
    effective_recall: Recall,
    shortlist: &[usize],
    total_options: usize,
) -> Result<QueryResult> {
    let tokens1 = call1.response.input_tokens;
    let Some((second, _)) = fit_with_recall(build_second, effective_recall) else {
        return Ok(QueryResult {
            scored: ScoredOptions::Skipped,
            plan: "skip",
            calls: vec![call1],
            total_tokens: tokens1,
        });
    };
    let resp2 = api.ask(&second)?;
    let total_tokens = tokens1.saturating_add(resp2.input_tokens);
    let probs = noul_probs_for(&resp2, shortlist, total_options)?;
    Ok(QueryResult {
        scored: ScoredOptions::Multi { probs },
        plan: "many_shortlist",
        calls: vec![
            call1,
            JevCallRecord {
                request: second,
                response: resp2,
            },
        ],
        total_tokens,
    })
}

/// Plans, enforces [`MAX_QUESTIONS_PER_REQUEST`] (64) and token size limits on
/// every request, executes 0..N calls via `api`, parses probabilities, and
/// records every request/response exchange.
pub fn query_decision<A: JevApi + ?Sized>(
    api: &mut A,
    view: &DecisionView<'_>,
    db: &CardDb,
    recall: Recall,
    order: &[usize],
) -> Result<QueryResult> {
    let (planned, effective_recall) = plan(view, db, recall, order);
    match planned {
        Plan::Skip => Ok(QueryResult {
            scored: ScoredOptions::Skipped,
            plan: "skip",
            calls: Vec::new(),
            total_tokens: 0,
        }),
        Plan::One(req) => {
            let resp = api.ask(&req)?;
            let total_tokens = resp.input_tokens;
            let optional = view.decision.min == 0;
            let keys = choice_keys(view, order, optional);
            let probs = choice_probs(&resp, "pick", &keys)?;
            Ok(QueryResult {
                scored: ScoredOptions::Choice {
                    indices: order.to_vec(),
                    probs,
                    optional,
                },
                plan: "one",
                calls: vec![JevCallRecord {
                    request: req,
                    response: resp,
                }],
                total_tokens,
            })
        }
        Plan::Chunked { first, chunks } => {
            let resp1 = api.ask(&first)?;
            let mut winners = Vec::with_capacity(chunks.len());
            for (ci, chunk) in chunks.iter().enumerate() {
                let ckeys = choice_keys(view, chunk, false);
                let cprobs = choice_probs(&resp1, &format!("pick{ci}"), &ckeys)?;
                winners.push(chunk[argmax(&cprobs)]);
            }
            let optional = view.decision.min == 0;
            let limit = MAX_CHOICE_OPTIONS - usize::from(optional);
            let capped = &winners[..winners.len().min(limit)];
            let call1 = JevCallRecord {
                request: first,
                response: resp1,
            };
            finish_chunked_with(
                api,
                call1,
                |r| final_request(view, db, r, capped, optional),
                effective_recall,
                view,
                capped,
                optional,
            )
        }
        Plan::Many(req) => {
            let resp = api.ask(&req)?;
            let total_tokens = resp.input_tokens;
            let probs = noul_probs(&resp, view.decision.options.len())?;
            Ok(QueryResult {
                scored: ScoredOptions::Multi { probs },
                plan: "many",
                calls: vec![JevCallRecord {
                    request: req,
                    response: resp,
                }],
                total_tokens,
            })
        }
        Plan::ManyShortlist { first, chunks } => {
            let resp1 = api.ask(&first)?;
            let mut ranked_chunks = Vec::with_capacity(chunks.len());
            for (ci, chunk) in chunks.iter().enumerate() {
                let ckeys = choice_keys(view, chunk, false);
                let cprobs = choice_probs(&resp1, &format!("pick{ci}"), &ckeys)?;
                let mut positions: Vec<usize> = (0..chunk.len()).collect();
                positions.sort_by(|&a, &b| cprobs[b].total_cmp(&cprobs[a]).then_with(|| a.cmp(&b)));
                ranked_chunks.push(positions.into_iter().map(|pos| chunk[pos]).collect());
            }
            let shortlist = select_shortlist(&ranked_chunks, view.decision.min);
            let call1 = JevCallRecord {
                request: first,
                response: resp1,
            };
            finish_many_shortlist_with(
                api,
                call1,
                |r| build_noul_request(view, db, r, &shortlist),
                effective_recall,
                &shortlist,
                view.decision.options.len(),
            )
        }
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
    let indices: Vec<usize> = (0..n).collect();
    noul_probs_for(resp, &indices, n)
}

/// Extracts Noul probabilities for `"o{idx}"` for each `idx` in `indices` into a
/// vector of length `total_options`, leaving non-shortlisted indices at `0.0`.
fn noul_probs_for(resp: &JevResponse, indices: &[usize], total_options: usize) -> Result<Vec<f64>> {
    let mut out = vec![0.0; total_options];
    for &idx in indices {
        let id = format!("o{idx}");
        let Some(ans) = resp.answers.get(&id) else {
            bail!("missing Jev noul answer '{id}'");
        };
        let Some(p) = ans.get("noul").and_then(Value::as_f64) else {
            bail!("missing numeric 'noul' in Jev answer '{id}'");
        };
        if !p.is_finite() {
            bail!("non-finite 'noul' value in Jev answer '{id}'");
        }
        out[idx] = p.clamp(0.0, 1.0);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::board::Board;
    use crate::engine::decision::Decision;
    use crate::engine::RawMessage;
    use crate::jev::FakeJev;

    #[test]
    fn chunked_call_2_over_limits_is_skipped_without_sending() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cards.cdb");
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE datas(id integer primary key, ot integer, alias integer, setcode integer,
                type integer, atk integer, def integer, level integer, race integer, attribute integer, category integer);
             CREATE TABLE texts(id integer primary key, name text, desc text);
             INSERT INTO datas VALUES (100, 3, 0, 0, 33, 2000, 1500, 4, 1, 1, 0);
             INSERT INTO texts VALUES (100, 'Alpha', '');",
        )
        .unwrap();
        let db = CardDb::open(&path).unwrap();

        let mut body = vec![0u8, 0u8];
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&2u32.to_le_bytes());
        for i in 0..2u32 {
            body.extend_from_slice(&100u32.to_le_bytes());
            body.push(0);
            body.push(sys::LOCATION_HAND as u8);
            body.extend_from_slice(&i.to_le_bytes());
            body.extend_from_slice(&0u32.to_le_bytes());
        }
        let d = Decision::parse(
            &RawMessage {
                kind: sys::MSG_SELECT_CARD as u8,
                body,
            },
            &db,
            &[],
        )
        .unwrap()
        .unwrap();
        let board = Board::default();
        let view = DecisionView {
            decision: &d,
            turn: 1,
            phase: 0x04,
            life_points: [8000, 8000],
            me: 0,
            board: &board,
            prompt: None,
        };

        let call1 = JevCallRecord {
            request: JevRequest {
                state: json!({}),
                questions: Map::new(),
            },
            response: JevResponse {
                answers: Map::new(),
                input_tokens: 777,
            },
        };
        let huge_blob = "x".repeat(80_000);
        let mut fake = FakeJev::new(vec![]);
        let res = finish_chunked_with(
            &mut fake,
            call1,
            |_| JevRequest {
                state: json!({"huge": huge_blob}),
                questions: {
                    let mut q = Map::new();
                    q.insert("pick".into(), json!({"type": "choice"}));
                    q
                },
            },
            Recall::FULL,
            &view,
            &[0, 1],
            false,
        )
        .unwrap();

        assert_eq!(res.scored, ScoredOptions::Skipped);
        assert_eq!(res.plan, "skip");
        assert_eq!(res.calls.len(), 1);
        assert_eq!(res.total_tokens, 777);
        assert!(
            fake.requests().is_empty(),
            "oversized Call 2 must never be sent to JevApi"
        );
    }

    #[test]
    fn shortlist_call_2_over_limits_is_skipped_without_sending() {
        let call1 = JevCallRecord {
            request: JevRequest {
                state: json!({}),
                questions: Map::new(),
            },
            response: JevResponse {
                answers: Map::new(),
                input_tokens: 555,
            },
        };
        let huge_blob = "x".repeat(80_000);
        let mut fake = FakeJev::new(vec![]);
        let res = finish_many_shortlist_with(
            &mut fake,
            call1,
            |_| JevRequest {
                state: json!({"huge": huge_blob}),
                questions: {
                    let mut q = Map::new();
                    q.insert("o0".into(), json!({"type": "noul"}));
                    q
                },
            },
            Recall::FULL,
            &[0, 1],
            40,
        )
        .unwrap();

        assert_eq!(res.scored, ScoredOptions::Skipped);
        assert_eq!(res.plan, "skip");
        assert_eq!(res.calls.len(), 1);
        assert_eq!(res.total_tokens, 555);
        assert!(
            fake.requests().is_empty(),
            "oversized shortlist Call 2 must never be sent to JevApi"
        );
    }
}
