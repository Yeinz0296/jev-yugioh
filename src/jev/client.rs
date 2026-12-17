use super::{JevApi, JevRequest, JevResponse, ENDPOINT, MODEL};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::fmt;
use std::io;
use std::path::Path;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ATTEMPTS: usize = 5;
const MAX_ERROR_BODY_CHARS: usize = 500;
const API_KEY_ENV: &str = "TYPESAFE_API_KEY";

/// Low-level HTTP transport seam returning `(status, retry_after_secs, body)`.
pub trait Transport {
    fn send(&mut self, body: &Value) -> Result<(u16, Option<u64>, String)>;
}

impl<F> Transport for F
where
    F: FnMut(&Value) -> Result<(u16, Option<u64>, String)>,
{
    fn send(&mut self, body: &Value) -> Result<(u16, Option<u64>, String)> {
        self(body)
    }
}

/// Blocking `reqwest` transport for `POST https://api.typesafe.ai/v1/systemone`.
pub struct ReqwestTransport {
    client: reqwest::blocking::Client,
    api_key: String,
}

impl fmt::Debug for ReqwestTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReqwestTransport")
            .field("api_key", &"<redacted>")
            .finish()
    }
}

impl ReqwestTransport {
    fn new(api_key: String) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent("jev-yugioh")
            .build()
            .context("building Jev HTTP client")?;
        Ok(ReqwestTransport { client, api_key })
    }
}

impl Transport for ReqwestTransport {
    fn send(&mut self, body: &Value) -> Result<(u16, Option<u64>, String)> {
        let payload = serde_json::to_vec(body).context("serializing Jev request")?;
        let resp = self
            .client
            .post(ENDPOINT)
            .bearer_auth(&self.api_key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .map_err(|e| anyhow::anyhow!("jev: request failed: {e}"))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after);
        let text = resp
            .text()
            .map_err(|e| anyhow::anyhow!("jev: reading response body failed: {e}"))?;
        Ok((status, retry_after, text))
    }
}

fn parse_retry_after(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if let Ok(secs) = s.parse::<u64>() {
        return Some(secs);
    }
    s.parse::<f64>()
        .ok()
        .filter(|x| x.is_finite() && *x >= 0.0)
        .map(|x| x.ceil() as u64)
}

fn backoff_delay(attempt: usize, retry_after: Option<u64>) -> Duration {
    if let Some(secs) = retry_after {
        return Duration::from_secs(secs);
    }
    let shift = attempt.min(3);
    Duration::from_millis(500u64 << shift)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn load_api_key_from(dotenv_path: &Path, var_name: &str) -> Result<String> {
    match dotenvy::from_path(dotenv_path) {
        Ok(()) => {}
        Err(dotenvy::Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {}
        Err(dotenvy::Error::LineParse(_, idx)) => {
            bail!(
                "failed to parse {} at character {idx}",
                dotenv_path.display()
            );
        }
        Err(dotenvy::Error::Io(e)) => {
            bail!("failed to read {}: {}", dotenv_path.display(), e.kind());
        }
        Err(_) => bail!("failed to load {}", dotenv_path.display()),
    }
    match std::env::var(var_name) {
        Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
        _ => bail!("{var_name} is not set"),
    }
}

/// HTTP client for Jev's `/v1/systemone` endpoint with retry handling for 429/529.
pub struct HttpJev<T = ReqwestTransport> {
    _api_key: String,
    transport: T,
}

impl<T> fmt::Debug for HttpJev<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpJev")
            .field("api_key", &"<redacted>")
            .finish()
    }
}

impl HttpJev {
    /// Loads `./.env` (if present, without overriding existing env vars) and reads
    /// `TYPESAFE_API_KEY`. An empty value counts as missing.
    pub fn from_env() -> Result<HttpJev> {
        let key = load_api_key_from(Path::new(".env"), API_KEY_ENV)?;
        let transport = ReqwestTransport::new(key.clone())?;
        Ok(HttpJev {
            _api_key: key,
            transport,
        })
    }
}

impl<T: Transport> HttpJev<T> {
    pub fn with_transport(api_key: impl Into<String>, transport: T) -> HttpJev<T> {
        HttpJev {
            _api_key: api_key.into(),
            transport,
        }
    }
}

#[derive(Deserialize)]
struct RawResponse {
    answers: Map<String, Value>,
    usage: RawUsage,
}

#[derive(Deserialize)]
struct RawUsage {
    input_tokens: u64,
}

/// Builds the exact JSON HTTP body sent to Jev's `/v1/systemone` endpoint
/// (including `"model"`). Shared between [`HttpJev`] and [`super::worst_case_tokens`]
/// so wire formatting and token estimation cannot drift.
pub fn wire_body(req: &JevRequest) -> Value {
    json!({
        "model": MODEL,
        "state": req.state,
        "questions": req.questions,
    })
}

impl<T: Transport> JevApi for HttpJev<T> {
    fn ask(&mut self, req: &JevRequest) -> Result<JevResponse> {
        let body = wire_body(req);
        for attempt in 0..MAX_ATTEMPTS {
            let (status, retry_after, text) = self.transport.send(&body)?;
            if (200..=299).contains(&status) {
                let parsed: RawResponse =
                    serde_json::from_str(&text).context("jev: parsing response JSON")?;
                return Ok(JevResponse {
                    answers: parsed.answers,
                    input_tokens: parsed.usage.input_tokens,
                });
            }
            if matches!(status, 429 | 529) && attempt + 1 < MAX_ATTEMPTS {
                std::thread::sleep(backoff_delay(attempt, retry_after));
                continue;
            }
            let snippet = truncate_chars(&text, MAX_ERROR_BODY_CHARS);
            bail!("jev: HTTP {status}: {snippet}");
        }
        unreachable!("retry loop always returns on the final attempt")
    }
}

#[cfg(test)]
mod tests {
    use super::{backoff_delay, load_api_key_from, parse_retry_after};
    use std::time::Duration;

    #[test]
    fn backoff_schedule_and_retry_after() {
        assert_eq!(backoff_delay(0, None), Duration::from_millis(500));
        assert_eq!(backoff_delay(1, None), Duration::from_secs(1));
        assert_eq!(backoff_delay(2, None), Duration::from_secs(2));
        assert_eq!(backoff_delay(3, None), Duration::from_secs(4));
        assert_eq!(backoff_delay(0, Some(7)), Duration::from_secs(7));
        assert_eq!(parse_retry_after(" 3 "), Some(3));
        assert_eq!(parse_retry_after("1.2"), Some(2));
        assert_eq!(parse_retry_after("not-a-number"), None);
    }

    #[test]
    fn dotenv_loading_missing_empty_and_shell_override() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.env");
        let err = load_api_key_from(&missing, "JEV_TEST_KEY_MISSING")
            .unwrap_err()
            .to_string();
        assert_eq!(err, "JEV_TEST_KEY_MISSING is not set");

        let env_file = dir.path().join(".env");
        std::fs::write(
            &env_file,
            "JEV_TEST_KEY_FROM_FILE=from-file\n\
             JEV_TEST_KEY_EMPTY=\n\
             JEV_TEST_KEY_SHELL=from-file\n",
        )
        .unwrap();

        std::env::set_var("JEV_TEST_KEY_SHELL", "from-shell");
        assert_eq!(
            load_api_key_from(&env_file, "JEV_TEST_KEY_FROM_FILE").unwrap(),
            "from-file"
        );
        assert_eq!(
            load_api_key_from(&env_file, "JEV_TEST_KEY_SHELL").unwrap(),
            "from-shell"
        );
        let empty_err = load_api_key_from(&env_file, "JEV_TEST_KEY_EMPTY")
            .unwrap_err()
            .to_string();
        assert_eq!(empty_err, "JEV_TEST_KEY_EMPTY is not set");
        std::env::remove_var("JEV_TEST_KEY_FROM_FILE");
        std::env::remove_var("JEV_TEST_KEY_EMPTY");
        std::env::remove_var("JEV_TEST_KEY_SHELL");
    }
}
