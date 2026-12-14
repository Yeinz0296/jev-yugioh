use jev_yugioh::watchdog::{EngineClock, SharedLog, Watchdog};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

#[test]
fn engine_clock_is_idle_until_entered() {
    let clock = EngineClock::default();
    assert!(clock.busy_for().is_none());
    clock.enter();
    assert!(clock.busy_for().is_some());
    clock.leave();
    assert!(clock.busy_for().is_none());
}

#[test]
fn watchdog_ignores_time_outside_the_engine() {
    let clock = Arc::new(EngineClock::default());
    let fired = Arc::new(AtomicBool::new(false));
    let wd_fired = fired.clone();
    let _wd = Watchdog::arm(clock, Duration::from_millis(100), move || {
        wd_fired.store(true, Ordering::SeqCst);
    });
    thread::sleep(Duration::from_millis(300));
    assert!(!fired.load(Ordering::SeqCst));
}

#[test]
fn watchdog_fires_when_one_engine_call_is_too_long() {
    let clock = Arc::new(EngineClock::default());
    clock.enter();
    let (tx, rx) = mpsc::channel();
    let _wd = Watchdog::arm(clock, Duration::from_millis(100), move || {
        let _ = tx.send(());
    });
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok());
}

#[test]
fn does_not_fire_when_disarmed() {
    let clock = Arc::new(EngineClock::default());
    clock.enter();
    let (tx, rx) = mpsc::channel();
    let wd = Watchdog::arm(clock, Duration::from_millis(200), move || {
        let _ = tx.send(());
    });
    wd.disarm();
    assert!(rx.recv_timeout(Duration::from_millis(400)).is_err());
}

#[test]
fn shared_log_refuses_lines_after_end_with() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.jsonl");
    let mut log = SharedLog::create(&path).unwrap();
    log.write_all(b"{\"a\":1}\n").unwrap();
    assert!(log.end_with("{\"duel_end\":{}}"));
    assert!(log.write_all(b"{\"b\":2}\n").is_err());
    assert!(!log.end_with("{\"duel_end\":{}}"));
    drop(log);
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines, vec!["{\"a\":1}", "{\"duel_end\":{}}"]);
}

#[test]
fn shared_log_duel_end_line_blocks_watchdog() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.jsonl");
    let mut log = SharedLog::create(&path).unwrap();
    log.write_all(b"{\"duel_").unwrap();
    log.write_all(b"end\":{}}\n").unwrap();
    assert!(!log.end_with("{\"duel_end\":{\"reason\":\"timeout\"}}"));
    drop(log);
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines, vec!["{\"duel_end\":{}}"]);
}
