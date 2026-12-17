//! Client, spend budget, cost estimate, and offline fake for TypeSafe's Jev API.

pub mod budget;
pub mod client;
pub mod estimate;
pub mod fake;
pub mod questions;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use budget::{worst_case_tokens, Budget, BudgetedJev};
pub use client::{wire_body, HttpJev, ReqwestTransport, Transport};
pub use fake::FakeJev;

pub const MODEL: &str = "jev-1.14.0";
pub const ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
pub const USD_PER_INPUT_TOKEN: f64 = 0.042 / 1_000_000.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JevRequest {
    pub state: Value,
    pub questions: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JevResponse {
    pub answers: Map<String, Value>,
    pub input_tokens: u64,
}

pub trait JevApi {
    fn ask(&mut self, req: &JevRequest) -> Result<JevResponse>;
}
