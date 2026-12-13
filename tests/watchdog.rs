use std::sync::mpsc;
use std::time::Duration;
use yugioh_algo::watchdog::Watchdog;

#[test]
fn fires_when_not_disarmed_in_time() {
    let (tx, rx) = mpsc::channel();
    let _wd = Watchdog::arm(Duration::from_millis(50), move || tx.send(()).unwrap());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
}

#[test]
fn does_not_fire_when_disarmed() {
    let (tx, rx) = mpsc::channel();
    let wd = Watchdog::arm(Duration::from_millis(200), move || {
        let _ = tx.send(());
    });
    wd.disarm();
    assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
}

use std::io::Write;
use std::sync::Arc;
use yugioh_algo::watchdog::{Claim, ClaimingLog};

#[test]
fn only_one_side_claims_the_ending() {
    let c = Claim::default();
    assert!(c.claim_for_duel());
    assert!(!c.claim_for_watchdog());
    assert!(!c.watchdog_won());
    let c = Claim::default();
    assert!(c.claim_for_watchdog());
    assert!(!c.claim_for_duel());
    assert!(c.watchdog_won());
}

#[test]
fn duel_end_line_is_written_when_the_duel_claims_first() {
    let claim = Arc::new(Claim::default());
    let mut out = Vec::new();
    {
        let mut log = ClaimingLog::new(&mut out, claim.clone());
        log.write_all(b"{\"a\":1}\n").unwrap();
        log.write_all(b"{\"duel_").unwrap();
        log.write_all(b"end\":{}}\n").unwrap();
    }
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "{\"a\":1}\n{\"duel_end\":{}}\n"
    );
    assert!(!claim.claim_for_watchdog());
}

#[test]
fn duel_end_line_is_refused_when_the_watchdog_claimed_first() {
    let claim = Arc::new(Claim::default());
    assert!(claim.claim_for_watchdog());
    let mut out = Vec::new();
    {
        let mut log = ClaimingLog::new(&mut out, claim);
        log.write_all(b"{\"a\":1}\n").unwrap();
        assert!(log.write_all(b"{\"duel_end\":{}}\n").is_err());
    }
    assert_eq!(String::from_utf8(out).unwrap(), "{\"a\":1}\n");
}
