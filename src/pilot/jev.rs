//! A Pilot backed by TypeSafe's Jev API, shaped by a [`PilotProfile`].

use super::{Choice, DecisionView, GreedyPilot, Pilot, PilotProfile};
use crate::data::cards::CardDb;
use crate::engine::decision::Decision;
use crate::jev::questions::{self, Plan, Recall, DO_NOTHING_KEY, MAX_CHOICE_OPTIONS};
use crate::jev::{JevApi, JevResponse};
use anyhow::Result;
use rand_chacha::rand_core::{RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// Number of top `(label, probability)` pairs logged in `note.probs`.
const TOP_PROBS_LIMIT: usize = 5;

/// Maximum random permutations tried when constructing a multi-pick natural error.
const ERROR_PERMUTATION_TRIES: usize = 16;

/// Pilot that asks Jev for probability distributions and applies a [`PilotProfile`].
pub struct JevPilot<'a, A: JevApi> {
    api: A,
    db: &'a CardDb,
    profile: PilotProfile,
    rng: ChaCha8Rng,
}

impl<'a, A: JevApi> JevPilot<'a, A> {
    pub fn new(api: A, db: &'a CardDb, profile: PilotProfile, seed: u64) -> Self {
        JevPilot {
            api,
            db,
            profile,
            rng: ChaCha8Rng::seed_from_u64(seed),
        }
    }

    pub fn api(&self) -> &A {
        &self.api
    }

    pub fn api_mut(&mut self) -> &mut A {
        &mut self.api
    }

    pub fn into_api(self) -> A {
        self.api
    }

    pub fn profile(&self) -> &PilotProfile {
        &self.profile
    }

    fn draw_chance(&mut self, prob: f64) -> bool {
        if prob <= 0.0 {
            return false;
        }
        if prob >= 1.0 {
            return true;
        }
        next_unit_f64(&mut self.rng) < prob
    }

    fn draw_recall(&mut self) -> (Recall, Vec<&'static str>) {
        let forget_graves = self.draw_chance(self.profile.memory);
        let forget_banished = self.draw_chance(self.profile.memory);
        let forget_my_deck = self.draw_chance(self.profile.memory);
        let recall = Recall {
            graves: !forget_graves,
            banished: !forget_banished,
            my_deck: !forget_my_deck,
        };
        let mut forgot = Vec::new();
        if forget_graves {
            forgot.push("graves");
        }
        if forget_banished {
            forgot.push("banished");
        }
        if forget_my_deck {
            forgot.push("my_deck");
        }
        (recall, forgot)
    }

    fn resolve_choice(
        &mut self,
        view: &DecisionView<'_>,
        resp: &JevResponse,
        option_order: &[usize],
        optional: bool,
    ) -> Result<SinglePickOutcome> {
        let mut keys: Vec<String> = option_order
            .iter()
            .map(|&idx| view.decision.options[idx].label.clone())
            .collect();
        let mut mapped: Vec<Option<usize>> = option_order.iter().copied().map(Some).collect();
        if optional {
            keys.push(DO_NOTHING_KEY.to_string());
            mapped.push(None);
        }

        let probs = questions::choice_probs(resp, "pick", &keys)?;
        let jev_top_pos = argmax(&probs);
        let jev_top = Some(keys[jev_top_pos].clone());

        let picked_pos = if self.profile.temperature <= 0.0 {
            jev_top_pos
        } else {
            sample_temperature(&mut self.rng, &probs, self.profile.temperature)
        };
        let temp_changed = picked_pos != jev_top_pos;
        let top_probs = top_k_probs(&keys, &probs, TOP_PROBS_LIMIT);

        let candidate = match mapped[picked_pos] {
            Some(idx) => vec![idx],
            None => Vec::new(),
        };
        if view.decision.encode(&candidate).is_ok() {
            Ok(SinglePickOutcome {
                picks: candidate,
                confidence: Some(probs[picked_pos] as f32),
                jev_top,
                temp_changed,
                fallback: false,
                top_probs,
            })
        } else {
            let greedy = GreedyPilot::new(self.db).decide(view)?;
            Ok(SinglePickOutcome {
                picks: greedy.picks,
                confidence: None,
                jev_top,
                temp_changed: false,
                fallback: true,
                top_probs,
            })
        }
    }

    fn resolve_many(
        &mut self,
        view: &DecisionView<'_>,
        resp: &JevResponse,
    ) -> Result<SinglePickOutcome> {
        let d = view.decision;
        let n = d.options.len();
        let q = questions::noul_probs(resp, n)?;
        let keys: Vec<String> = d.options.iter().map(|o| o.label.clone()).collect();
        let top_probs = top_k_probs(&keys, &q, TOP_PROBS_LIMIT);

        let jev_top = (!keys.is_empty()).then(|| keys[argmax(&q)].clone());
        let k = q.iter().filter(|&&p| p > 0.5).count().clamp(d.min, d.max);

        let mut base_rank: Vec<usize> = (0..n).collect();
        base_rank.sort_by(|&a, &b| q[b].total_cmp(&q[a]).then_with(|| a.cmp(&b)));
        let base_picks = first_encodable_prefix(d, &base_rank, k);

        let ranked = if self.profile.temperature > 0.0 {
            let scores: Vec<f64> = q
                .iter()
                .map(|&p| logit(p) + self.profile.temperature * gumbel(&mut self.rng))
                .collect();
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then_with(|| a.cmp(&b)));
            order
        } else {
            base_rank
        };

        if let Some(picks) = first_encodable_prefix(d, &ranked, k) {
            let temp_changed = if self.profile.temperature > 0.0 {
                match base_picks {
                    Some(ref bp) => {
                        let a: BTreeSet<usize> = picks.iter().copied().collect();
                        let b: BTreeSet<usize> = bp.iter().copied().collect();
                        a != b
                    }
                    None => true,
                }
            } else {
                false
            };
            let confidence = if picks.is_empty() {
                let max_q = q.iter().copied().fold(0.0_f64, f64::max);
                Some((1.0 - max_q) as f32)
            } else {
                let mean = picks.iter().map(|&i| q[i]).sum::<f64>() / picks.len() as f64;
                Some(mean as f32)
            };
            Ok(SinglePickOutcome {
                picks,
                confidence,
                jev_top,
                temp_changed,
                fallback: false,
                top_probs,
            })
        } else {
            let greedy = GreedyPilot::new(self.db).decide(view)?;
            Ok(SinglePickOutcome {
                picks: greedy.picks,
                confidence: None,
                jev_top,
                temp_changed: false,
                fallback: true,
                top_probs,
            })
        }
    }

    fn random_legal_pick(&mut self, view: &DecisionView<'_>) -> Option<Vec<usize>> {
        let d = view.decision;
        let n = d.options.len();
        if d.max == 1 {
            let mut candidates: Vec<Vec<usize>> = (0..n)
                .filter(|&i| d.encode(&[i]).is_ok())
                .map(|i| vec![i])
                .collect();
            if d.min == 0 && d.encode(&[]).is_ok() {
                candidates.push(Vec::new());
            }
            if candidates.is_empty() {
                return None;
            }
            let pick = rand_usize(&mut self.rng, candidates.len());
            return Some(candidates.swap_remove(pick));
        }

        let max_len = d.max.min(n);
        let mut perm: Vec<usize> = (0..n).collect();
        for _ in 0..ERROR_PERMUTATION_TRIES {
            shuffle(&mut self.rng, &mut perm);
            let mut lengths: Vec<usize> = (d.min..=max_len).collect();
            if d.min == 0 && lengths.len() > 1 {
                shuffle(&mut self.rng, &mut lengths);
            }
            for len in lengths {
                let prefix = &perm[..len];
                if d.encode(prefix).is_ok() {
                    return Some(prefix.to_vec());
                }
            }
        }
        None
    }
}

struct SinglePickOutcome {
    picks: Vec<usize>,
    confidence: Option<f32>,
    jev_top: Option<String>,
    temp_changed: bool,
    fallback: bool,
    top_probs: Map<String, Value>,
}

impl<A: JevApi> Pilot for JevPilot<'_, A> {
    fn name(&self) -> &str {
        "jev"
    }

    fn decide(&mut self, view: &DecisionView) -> Result<Choice> {
        let (recall, forgot) = self.draw_recall();
        let n = view.decision.options.len();
        let mut order: Vec<usize> = (0..n).collect();
        shuffle(&mut self.rng, &mut order);

        let planned = questions::plan(view, self.db, recall, &order);
        let (mut outcome, tokens, calls, skipped) = match planned {
            Plan::Skip => {
                let greedy = GreedyPilot::new(self.db).decide(view)?;
                let note = json!({
                    "profile": self.profile.name,
                    "jev_top": Value::Null,
                    "effect": Value::Null,
                    "forgot": forgot,
                    "probs": Map::<String, Value>::new(),
                    "tokens": 0u64,
                    "calls": 0u32,
                    "fallback": false,
                    "skipped": true,
                });
                return Ok(Choice {
                    picks: greedy.picks,
                    confidence: None,
                    note: Some(note),
                });
            }
            Plan::One(req) => {
                let resp = self.api.ask(&req)?;
                let tokens = resp.input_tokens;
                let optional = view.decision.min == 0;
                let out = self.resolve_choice(view, &resp, &order, optional)?;
                (out, tokens, 1u32, false)
            }
            Plan::Chunked { first, chunks } => {
                let resp1 = self.api.ask(&first)?;
                let mut tokens = resp1.input_tokens;
                let mut winners = Vec::with_capacity(chunks.len());
                for (ci, chunk) in chunks.iter().enumerate() {
                    let ckeys: Vec<String> = chunk
                        .iter()
                        .map(|&idx| view.decision.options[idx].label.clone())
                        .collect();
                    let cprobs = questions::choice_probs(&resp1, &format!("pick{ci}"), &ckeys)?;
                    winners.push(chunk[argmax(&cprobs)]);
                }
                let effective_recall = Recall {
                    graves: recall.graves && first.state.get("your_graveyard").is_some(),
                    banished: recall.banished && first.state.get("banished").is_some(),
                    my_deck: recall.my_deck && first.state.get("your_deck").is_some(),
                };
                let second = questions::final_request(view, self.db, effective_recall, &winners);
                let resp2 = self.api.ask(&second)?;
                tokens = tokens.saturating_add(resp2.input_tokens);
                let optional = view.decision.min == 0;
                let limit = MAX_CHOICE_OPTIONS - usize::from(optional);
                let capped = &winners[..winners.len().min(limit)];
                let out = self.resolve_choice(view, &resp2, capped, optional)?;
                (out, tokens, 2u32, false)
            }
            Plan::Many(req) => {
                let resp = self.api.ask(&req)?;
                let tokens = resp.input_tokens;
                let out = self.resolve_many(view, &resp)?;
                (out, tokens, 1u32, false)
            }
        };

        let error_fired = self.draw_chance(self.profile.error_rate);
        if error_fired {
            if let Some(random_picks) = self.random_legal_pick(view) {
                outcome.picks = random_picks;
                outcome.confidence = None;
            }
        }

        let effect: Option<&'static str> = if error_fired {
            Some("error")
        } else if outcome.temp_changed {
            Some("temperature")
        } else if !forgot.is_empty() {
            Some("memory")
        } else {
            None
        };

        let note = json!({
            "profile": self.profile.name,
            "jev_top": outcome.jev_top,
            "effect": effect,
            "forgot": forgot,
            "probs": Value::Object(outcome.top_probs),
            "tokens": tokens,
            "calls": calls,
            "fallback": outcome.fallback,
            "skipped": skipped,
        });

        Ok(Choice {
            picks: outcome.picks,
            confidence: outcome.confidence,
            note: Some(note),
        })
    }
}

fn first_encodable_prefix(d: &Decision, ranked: &[usize], k: usize) -> Option<Vec<usize>> {
    let max_len = d.max.min(ranked.len());
    for len in k..=max_len {
        let prefix = &ranked[..len];
        if d.encode(prefix).is_ok() {
            return Some(prefix.to_vec());
        }
    }
    None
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

fn top_k_probs(keys: &[String], probs: &[f64], limit: usize) -> Map<String, Value> {
    let mut indices: Vec<usize> = (0..keys.len().min(probs.len())).collect();
    indices.sort_by(|&a, &b| probs[b].total_cmp(&probs[a]).then_with(|| a.cmp(&b)));
    indices.truncate(limit);
    let mut map = Map::new();
    for i in indices {
        map.insert(keys[i].clone(), json!(probs[i]));
    }
    map
}

fn logit(p: f64) -> f64 {
    let c = p.clamp(1e-6, 1.0 - 1e-6);
    (c / (1.0 - c)).ln()
}

fn next_unit_f64(rng: &mut ChaCha8Rng) -> f64 {
    ((rng.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

fn next_open_unit_f64(rng: &mut ChaCha8Rng) -> f64 {
    (((rng.next_u64() >> 11) as f64) + 0.5) * (1.0 / ((1u64 << 53) as f64))
}

fn gumbel(rng: &mut ChaCha8Rng) -> f64 {
    let u = next_open_unit_f64(rng);
    -(-u.ln()).ln()
}

fn rand_usize(rng: &mut ChaCha8Rng, upper: usize) -> usize {
    debug_assert!(upper > 0);
    let n = upper as u64;
    let zone = u64::MAX - (u64::MAX % n);
    loop {
        let v = rng.next_u64();
        if v < zone {
            return (v % n) as usize;
        }
    }
}

fn shuffle(rng: &mut ChaCha8Rng, slice: &mut [usize]) {
    for i in (1..slice.len()).rev() {
        let j = rand_usize(rng, i + 1);
        slice.swap(i, j);
    }
}

fn sample_temperature(rng: &mut ChaCha8Rng, probs: &[f64], temperature: f64) -> usize {
    let mut max_lp = f64::NEG_INFINITY;
    for &p in probs {
        if p > 0.0 {
            let lp = p.ln();
            if lp > max_lp {
                max_lp = lp;
            }
        }
    }
    if !max_lp.is_finite() {
        return rand_usize(rng, probs.len());
    }
    let mut weights = Vec::with_capacity(probs.len());
    let mut sum = 0.0;
    for &p in probs {
        let w = if p > 0.0 {
            ((p.ln() - max_lp) / temperature).exp()
        } else {
            0.0
        };
        weights.push(w);
        sum += w;
    }
    if sum <= 0.0 || !sum.is_finite() {
        return argmax(probs);
    }
    let target = next_unit_f64(rng) * sum;
    let mut acc = 0.0;
    let mut last_nonzero = 0;
    for (i, &w) in weights.iter().enumerate() {
        if w > 0.0 {
            last_nonzero = i;
            acc += w;
            if target < acc {
                return i;
            }
        }
    }
    last_nonzero
}
