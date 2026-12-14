use super::{JevApi, JevRequest, JevResponse, USD_PER_INPUT_TOKEN};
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

/// Conservative upper bound on input tokens: serialized request bytes / 3, rounded up.
pub fn worst_case_tokens(req: &JevRequest) -> u64 {
    let bytes = serde_json::to_vec(req).map_or(usize::MAX, |v| v.len());
    (bytes as u64).div_ceil(3)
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
