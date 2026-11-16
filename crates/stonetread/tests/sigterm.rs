//! `stonetread::shutdown_signal()` completes on SIGTERM (review A8; phase 7 brief 2.10).
//!
//! A test binary of its own, with this one test: it sends SIGTERM to its own process. Under plain
//! `cargo test` the tests of one file share a process, so in tests/shutdown.rs it would also end
//! `shutdown_signal_waits_without_a_signal`'s wait. nextest runs each test in its own process
//! either way.

#![cfg(unix)]

use std::time::Duration;

use stonetread::shutdown_signal;

/// The brief says `nix::sys::signal::raise`; `kill` sends the same SIGTERM to this process
/// without a new dependency.
#[tokio::test]
async fn shutdown_signal_completes_on_sigterm() {
    let mut signal = Box::pin(shutdown_signal());
    // Polled once, it listens; until a signal comes it does not complete.
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut signal)
            .await
            .is_err()
    );
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()
        .expect("kill can be run");
    assert!(sent.success());
    tokio::time::timeout(Duration::from_secs(5), signal)
        .await
        .expect("the signal within 5 s");
}
