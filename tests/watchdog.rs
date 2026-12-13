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
