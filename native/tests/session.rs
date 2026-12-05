use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use spacevibe_deck::terminal::Session;

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    done()
}

fn screen_lines(session: &Session) -> Vec<String> {
    let snapshot = session.engine().snapshot();
    (0..snapshot.lines.len())
        .map(|row| snapshot.line_text(row).trim_end().to_string())
        .collect()
}

fn screen(session: &Session) -> String {
    screen_lines(session).join("\n")
}

/// Drops on another thread so that a hang fails the test instead of stalling it.
fn drop_within(session: Session, limit: Duration) {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        drop(session);
        let _ = done.send(());
    });
    finished
        .recv_timeout(limit)
        .expect("dropping the session hung");
}

#[test]
fn a_command_runs_and_the_session_drops_promptly() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = wakes.clone();
    let session = Session::spawn(24, 80, move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    session.send(b"echo deck-ok\r").unwrap();
    assert!(
        wait_until(Duration::from_secs(20), || screen_lines(&session)
            .iter()
            .any(|line| line == "deck-ok")),
        "no output line; screen:\n{}",
        screen(&session)
    );
    assert!(wakes.load(Ordering::SeqCst) > 0);
    assert!(!session.has_exited());
    drop_within(session, Duration::from_secs(5));
}

#[test]
fn the_pane_environment_reaches_the_shell() {
    let session = Session::spawn(24, 80, || {}).unwrap();
    let command: &[u8] = if cfg!(windows) {
        b"\"$env:TERM|$env:COLORTERM|$env:TERM_PROGRAM\"\r"
    } else {
        b"echo \"$TERM|$COLORTERM|$TERM_PROGRAM\"\r"
    };
    session.send(command).unwrap();
    assert!(
        wait_until(Duration::from_secs(20), || screen_lines(&session)
            .iter()
            .any(|line| line == "xterm-256color|truecolor|SpaceVibeDeck")),
        "no environment line; screen:\n{}",
        screen(&session)
    );
    drop_within(session, Duration::from_secs(5));
}

#[test]
fn a_shell_that_exits_is_reported() {
    let session = Session::spawn(24, 80, || {}).unwrap();
    session.send(b"exit\r").unwrap();
    assert!(
        wait_until(Duration::from_secs(20), || session.has_exited()),
        "still running; screen:\n{}",
        screen(&session)
    );
    drop_within(session, Duration::from_secs(5));
}

#[test]
fn resizing_and_dropping_during_streaming_output_is_safe() {
    let mut session = Session::spawn(24, 80, || {}).unwrap();
    let command: &[u8] = if cfg!(windows) {
        b"while ($true) { 'x' * 60 }\r"
    } else {
        b"yes xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\r"
    };
    session.send(command).unwrap();
    assert!(
        wait_until(Duration::from_secs(20), || screen(&session)
            .contains("xxxxxxxxxx\nxxxxxxxxxx")),
        "no stream; screen:\n{}",
        screen(&session)
    );
    for (rows, cols) in [(0, 0), (1, 1), (200, 3), (3, 300), (24, 80)] {
        session.resize(rows, cols).unwrap();
        thread::sleep(Duration::from_millis(50));
        session.engine().snapshot();
    }
    drop_within(session, Duration::from_secs(5));
}

#[test]
fn dropping_right_after_spawn_does_not_hang() {
    let session = Session::spawn(0, 0, || {}).unwrap();
    drop_within(session, Duration::from_secs(5));
}
