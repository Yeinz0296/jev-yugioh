use super::{wire_body, JevApi, JevRequest, JevResponse, USD_PER_INPUT_TOKEN};
use anyhow::{bail, Result};
use std::sync::{Arc, Mutex};

/// Hard dollar cap on Jev input-token spend.
#[derive(Debug, Clone)]
pub struct Budget {
    cap_usd: f64,
    spent_usd: f64,
}

impl Budget {
    pub fn new(cap_usd: f64) -> Budget {
        Budget {
            cap_usd,
            spent_usd: 0.0,
        }
    }

    pub fn can_afford(&self, worst_tokens: u64) -> bool {
        self.spent_usd + (worst_tokens as f64) * USD_PER_INPUT_TOKEN <= self.cap_usd
    }

    pub fn charge(&mut self, tokens: u64) {
        self.spent_usd += (tokens as f64) * USD_PER_INPUT_TOKEN;
    }

    pub fn spent_usd(&self) -> f64 {
        self.spent_usd
    }

    pub fn cap_usd(&self) -> f64 {
        self.cap_usd
    }
}

/// Worst-case token bound parameters calibrated against the 102 smoke-duel Jev calls
/// (0 of 102 calls above the bound; actual/bound = 0.60–0.79, specifically 0.597–0.792):
/// `body_bytes.div_ceil(2) + 400 + 100 * questions`.
const WORST_CASE_BYTES_PER_TOKEN: u64 = 2;
const WORST_CASE_FIXED_TOKENS: u64 = 400;
const WORST_CASE_PER_QUESTION_TOKENS: u64 = 100;

/// Conservative upper bound on Jev input tokens for the exact HTTP body sent by
/// [`super::HttpJev`] (including `"model"`), calibrated against the 102 smoke-duel
/// calls (0 of 102 above the bound; actual/bound 0.60–0.79).
pub fn worst_case_tokens(req: &JevRequest) -> u64 {
    let Ok(bytes) = serde_json::to_vec(&wire_body(req)).map(|v| v.len() as u64) else {
        return u64::MAX;
    };
    let questions = req.questions.len() as u64;
    bytes
        .div_ceil(WORST_CASE_BYTES_PER_TOKEN)
        .saturating_add(WORST_CASE_FIXED_TOKENS)
        .saturating_add(WORST_CASE_PER_QUESTION_TOKENS.saturating_mul(questions))
}

/// Wraps any `JevApi` and refuses any call whose worst-case cost would cross `budget`.
pub struct BudgetedJev<A: JevApi> {
    inner: A,
    budget: Arc<Mutex<Budget>>,
}

impl<A: JevApi> BudgetedJev<A> {
    pub fn new(inner: A, budget: Arc<Mutex<Budget>>) -> Self {
        BudgetedJev { inner, budget }
    }

    pub fn budget(&self) -> Arc<Mutex<Budget>> {
        Arc::clone(&self.budget)
    }

    pub fn inner(&self) -> &A {
        &self.inner
    }

    pub fn into_inner(self) -> A {
        self.inner
    }
}

impl<A: JevApi> JevApi for BudgetedJev<A> {
    fn ask(&mut self, req: &JevRequest) -> Result<JevResponse> {
        let worst = worst_case_tokens(req);
        {
            let budget = self.budget.lock().unwrap_or_else(|e| e.into_inner());
            if !budget.can_afford(worst) {
                bail!("spend cap reached");
            }
        }
        let resp = self.inner.ask(req)?;
        {
            let mut budget = self.budget.lock().unwrap_or_else(|e| e.into_inner());
            budget.charge(resp.input_tokens);
        }
        Ok(resp)
    }
}
