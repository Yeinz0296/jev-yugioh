use jev_yugioh::jev::estimate::{duel_cost_usd, EST_CALLS_PER_SIDE, EST_TOKENS_PER_CALL};
use jev_yugioh::jev::{
    worst_case_tokens, Budget, BudgetedJev, FakeJev, HttpJev, JevApi, JevRequest, JevResponse,
    MODEL, USD_PER_INPUT_TOKEN,
};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn sample_request() -> JevRequest {
    let mut questions = Map::new();
    questions.insert(
        "pick".into(),
        json!({
            "type": "choice",
            "instructions": "Pick one.",
            "criteria": {"Attack": null, "Pass": null}
        }),
    );
    JevRequest {
        state: json!({"turn": 1}),
        questions,
    }
}

fn ok_body(input_tokens: u64) -> String {
    json!({
        "model": MODEL,
        "answers": {
            "pick": {
                "type": "choice",
                "choice": "Attack",
                "confidence": 0.9,
                "probabilities": {"Attack": 0.95, "Pass": 0.05}
            }
        },
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": 10
        }
    })
    .to_string()
}

#[test]
fn retries_429_then_succeeds() {
    let sends = Arc::new(AtomicUsize::new(0));
    let sends_cb = sends.clone();
    let mut responses = VecDeque::from(vec![
        (429, Some(0), "rate limited".to_string()),
        (200, None, ok_body(123)),
    ]);
    let mut client = HttpJev::with_transport("sk-test", move |body: &Value| {
        sends_cb.fetch_add(1, Ordering::SeqCst);
        assert_eq!(body["model"], MODEL);
        Ok(responses.pop_front().unwrap())
    });

    let resp = client.ask(&sample_request()).unwrap();
    assert_eq!(sends.load(Ordering::SeqCst), 2);
    assert_eq!(resp.input_tokens, 123);
    assert_eq!(resp.answers["pick"]["choice"], "Attack");
}

#[test]
fn gives_up_after_five_529s() {
    let sends = Arc::new(AtomicUsize::new(0));
    let sends_cb = sends.clone();
    let mut client = HttpJev::with_transport("sk-test", move |_body: &Value| {
        sends_cb.fetch_add(1, Ordering::SeqCst);
        Ok((529, Some(0), "overloaded".to_string()))
    });

    let err = client.ask(&sample_request()).unwrap_err().to_string();
    assert_eq!(sends.load(Ordering::SeqCst), 5);
    assert!(err.contains("529"), "{err}");
}

#[test]
fn does_not_retry_400() {
    let sends = Arc::new(AtomicUsize::new(0));
    let sends_cb = sends.clone();
    let long_body = "x".repeat(800);
    let mut client = HttpJev::with_transport("sk-test", move |_body: &Value| {
        sends_cb.fetch_add(1, Ordering::SeqCst);
        Ok((400, None, long_body.clone()))
    });

    let err = client.ask(&sample_request()).unwrap_err().to_string();
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    assert!(err.contains("400"), "{err}");
    assert!(
        err.len() < 600,
        "error body was not truncated: {}",
        err.len()
    );
}

#[test]
fn error_never_contains_the_key() {
    let mut client = HttpJev::with_transport("sk-test-SECRET", move |_body: &Value| {
        Ok((401, None, "{\"detail\":\"invalid api key\"}".to_string()))
    });

    let debug = format!("{client:?}");
    assert!(!debug.contains("SECRET"), "Debug leaked key: {debug}");

    let err = client.ask(&sample_request()).unwrap_err().to_string();
    assert!(err.contains("401"), "{err}");
    assert!(!err.contains("SECRET"), "Error leaked key: {err}");
}

#[test]
fn budget_refuses_call_that_could_cross_cap() {
    // Cap is $0.000042 = 1,000 tokens at $0.042 / 1M.
    let budget = Arc::new(Mutex::new(Budget::new(0.000_042)));
    let fake = FakeJev::new(vec![Ok(JevResponse {
        answers: Map::new(),
        input_tokens: 100,
    })]);
    let mut jev = BudgetedJev::new(fake, budget.clone());

    // Build a request whose serialized length is ~3,600 bytes -> ~1,200 worst-case tokens.
    let req = JevRequest {
        state: json!({"pad": "a".repeat(3600)}),
        questions: Map::new(),
    };
    assert!(worst_case_tokens(&req) >= 1_200);

    let err = jev.ask(&req).unwrap_err().to_string();
    assert!(err.contains("spend cap"), "{err}");
    assert_eq!(jev.inner().requests().len(), 0);
    assert_eq!(budget.lock().unwrap().spent_usd(), 0.0);
}

#[test]
fn budget_charges_actual_tokens() {
    let budget = Arc::new(Mutex::new(Budget::new(0.10)));
    let fake = FakeJev::new(vec![Ok(JevResponse {
        answers: Map::new(),
        input_tokens: 500,
    })]);
    let mut jev = BudgetedJev::new(fake, budget.clone());

    let resp = jev.ask(&sample_request()).unwrap();
    assert_eq!(resp.input_tokens, 500);
    let b = budget.lock().unwrap();
    assert_eq!(b.cap_usd(), 0.10);
    assert_eq!(b.spent_usd(), 500.0 * USD_PER_INPUT_TOKEN);
}

#[test]
fn fake_jev_from_jsonl_and_repeats_last() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fake.jsonl");
    std::fs::write(
        &path,
        "{\"answers\":{\"pick\":{\"choice\":\"Attack\"}},\"input_tokens\":42}\n\
         {\"error\":\"boom\"}\n",
    )
    .unwrap();

    let mut fake = FakeJev::from_jsonl(&path).unwrap();
    let req = sample_request();
    let r1 = fake.ask(&req).unwrap();
    assert_eq!(r1.input_tokens, 42);
    assert_eq!(r1.answers["pick"]["choice"], "Attack");

    let e2 = fake.ask(&req).unwrap_err().to_string();
    assert!(e2.contains("boom"), "{e2}");

    // Queue exhausted -> repeats the last response.
    let e3 = fake.ask(&req).unwrap_err().to_string();
    assert!(e3.contains("boom"), "{e3}");
    assert_eq!(fake.requests().len(), 3);
}

#[test]
fn estimate_duel_cost_scales_with_jev_sides() {
    assert_eq!(EST_CALLS_PER_SIDE, 50);
    assert_eq!(duel_cost_usd(0), 0.0);
    let one = (EST_CALLS_PER_SIDE * EST_TOKENS_PER_CALL) as f64 * USD_PER_INPUT_TOKEN;
    assert!((duel_cost_usd(1) - one).abs() < 1e-12);
    assert!((duel_cost_usd(2) - 2.0 * one).abs() < 1e-12);
}

#[test]
#[ignore = "live API call; costs money and needs TYPESAFE_API_KEY"]
fn live_jev_answers_a_choice() {
    let mut client = HttpJev::from_env().unwrap();
    let resp = client.ask(&sample_request()).unwrap();
    assert!(resp.input_tokens > 0);
    let pick = &resp.answers["pick"];
    assert!(pick.get("choice").is_some(), "{pick}");
    assert!(pick.get("probabilities").is_some(), "{pick}");
}
