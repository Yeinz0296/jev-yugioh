use super::{JevApi, JevRequest, JevResponse};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::fs;
use std::path::Path;

/// Offline scripted `JevApi` implementation for tests. Holds no secrets and does no network I/O.
#[derive(Debug, Clone)]
pub struct FakeJev {
    responses: Vec<Result<JevResponse, String>>,
    cursor: usize,
    requests: Vec<JevRequest>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FakeLine {
    Error { error: String },
    Ok(JevResponse),
}

impl FakeJev {
    pub fn new(responses: Vec<Result<JevResponse, String>>) -> FakeJev {
        FakeJev {
            responses,
            cursor: 0,
            requests: Vec::new(),
        }
    }

    /// Reads one `{"answers": ..., "input_tokens": n}` or `{"error": "..."}` per line.
    pub fn from_jsonl(path: &Path) -> Result<FakeJev> {
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut responses = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parsed: FakeLine = serde_json::from_str(trimmed)
                .with_context(|| format!("parsing {} line {}", path.display(), i + 1))?;
            match parsed {
                FakeLine::Ok(resp) => responses.push(Ok(resp)),
                FakeLine::Error { error } => responses.push(Err(error)),
            }
        }
        Ok(FakeJev::new(responses))
    }

    pub fn requests(&self) -> &[JevRequest] {
        &self.requests
    }
}

impl JevApi for FakeJev {
    fn ask(&mut self, req: &JevRequest) -> Result<JevResponse> {
        self.requests.push(req.clone());
        let Some(last) = self.responses.len().checked_sub(1) else {
            bail!("FakeJev has no scripted responses");
        };
        let idx = self.cursor.min(last);
        self.cursor = self.cursor.saturating_add(1);
        match &self.responses[idx] {
            Ok(resp) => Ok(resp.clone()),
            Err(msg) => bail!("{msg}"),
        }
    }
}
