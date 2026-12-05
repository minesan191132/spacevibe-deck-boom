//! What a pane's bytes go through between the PTY and the page: the streaming
//! UTF-8 decoder and batch limits of `electron/pty/stream.ts`, the OSC parser
//! and cwd probe of `electron/shell-integration.ts`, and the flow control that
//! stands in for `node-pty`'s pause and resume.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Cap for one emitted batch: `BATCH_MAX_BYTES` of `stream.ts`.
pub const BATCH_MAX_BYTES: usize = 64 * 1024;

/// Backlog ceiling before the PTY stops being read: `QUEUE_MAX_BYTES`.
pub const QUEUE_MAX_BYTES: usize = 64 * 8192;

/// Incremental UTF-8: an incomplete trailing sequence is held for the next
/// chunk, invalid bytes become U+FFFD (`TextDecoder` in streaming mode).
#[derive(Default)]
pub struct Utf8Stream {
    carry: Vec<u8>,
}

impl Utf8Stream {
    pub fn decode(&mut self, bytes: &[u8]) -> String {
        self.carry.extend_from_slice(bytes);
        let mut text = String::with_capacity(self.carry.len());
        let mut start = 0;
        loop {
            match std::str::from_utf8(&self.carry[start..]) {
                Ok(rest) => {
                    text.push_str(rest);
                    start = self.carry.len();
                    break;
                }
                Err(error) => {
                    let valid = start + error.valid_up_to();
                    text.push_str(&String::from_utf8_lossy(&self.carry[start..valid]));
                    start = valid;
                    match error.error_len() {
                        Some(length) => {
                            text.push('\u{fffd}');
                            start += length;
                        }
                        None => break,
                    }
                }
            }
        }
        self.carry.drain(..start);
        text
    }

    /// Release a held-back partial sequence; call once, at exit.
    pub fn flush(&mut self) -> String {
        let tail = String::from_utf8_lossy(&self.carry).into_owned();
        self.carry.clear();
        tail
    }
}

const OSC_PREFIX: &[u8] = b"\x1b]";
const MAX_PENDING_BYTES: usize = 128 * 1024;
const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

#[derive(Debug, PartialEq)]
pub enum ShellEvent {
    /// OSC 133;B.
    PromptReady,
    /// OSC 9;9, unquoted and not yet validated.
    CurrentDirectory(String),
}

/// Carries whatever it could not finish into the next chunk.
#[derive(Default)]
pub struct ShellIntegration {
    pending: Vec<u8>,
}

impl ShellIntegration {
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn parse(&mut self, chunk: &str) -> Vec<ShellEvent> {
        let mut input = std::mem::take(&mut self.pending);
        input.extend_from_slice(chunk.as_bytes());
        if input.len() > MAX_PENDING_BYTES {
            input.drain(..input.len() - MAX_PENDING_BYTES);
        }
        let mut events = Vec::new();
        let mut cursor = 0;
        while let Some(relative) = find(&input[cursor..], OSC_PREFIX) {
            let start = cursor + relative;
            let payload_start = start + OSC_PREFIX.len();
            let Some((length, terminator)) = find_terminator(&input[payload_start..]) else {
                self.pending = input.split_off(start);
                return events;
            };
            // A payload that is not valid UTF-8 is skipped.
            if let Ok(payload) = std::str::from_utf8(&input[payload_start..payload_start + length])
            {
                events.extend(parse_payload(payload));
            }
            cursor = payload_start + length + terminator;
        }
        // A trailing ESC may be the start of the next OSC.
        if input.last() == Some(&ESC) {
            self.pending = vec![ESC];
        }
        events
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// BEL, or ST (`ESC \`): the payload length and the terminator's.
fn find_terminator(input: &[u8]) -> Option<(usize, usize)> {
    input.iter().enumerate().find_map(|(index, byte)| {
        if *byte == BEL {
            Some((index, 1))
        } else if *byte == ESC && input.get(index + 1) == Some(&b'\\') {
            Some((index, 2))
        } else {
            None
        }
    })
}

fn parse_payload(payload: &str) -> Option<ShellEvent> {
    if payload == "133;B" {
        return Some(ShellEvent::PromptReady);
    }
    let raw = payload.strip_prefix("9;9;")?.trim();
    let unquoted = raw
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(raw);
    (!unquoted.is_empty()).then(|| ShellEvent::CurrentDirectory(unquoted.to_string()))
}

/// A root that must never reach the filesystem: probing a share is a network
/// call that offers the user's NTLM credentials to that host. Windows spells a
/// share too many ways to list (`\\h\s`, `\??\UNC\h\s`, ...), so there only a
/// drive letter followed by a separator passes.
pub fn has_rejected_root(candidate: &str) -> bool {
    let bytes = candidate.trim().as_bytes();
    if cfg!(windows) {
        !(bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
    } else {
        bytes.starts_with(b"//")
    }
}

/// Whether a candidate is worth a filesystem call at all; no I/O.
pub fn is_probable_cwd(candidate: &str) -> bool {
    let trimmed = candidate.trim();
    !has_rejected_root(trimmed) && (cfg!(windows) || trimmed.starts_with('/'))
}

/// How many candidates from one batch get a filesystem call. Terminal output
/// is untrusted and a batch has room for thousands.
const MAX_CWD_PROBES: usize = 8;

/// The newest candidate that names an existing directory.
pub fn validate_cwd_candidates(candidates: &[String]) -> Option<String> {
    candidates
        .iter()
        .filter(|c| is_probable_cwd(c))
        .rev()
        .take(MAX_CWD_PROBES)
        .map(|c| c.trim())
        .find(|c| std::path::Path::new(c).is_dir())
        .map(str::to_string)
}

/// ConPTY as `portable-pty` opens it asks for the cursor position before it
/// shows anything. A new console's cursor is at the origin, so the host
/// answers and removes the question: the page may not know the pane yet, and
/// `node-pty` (which Electron uses) never asks.
pub fn answer_startup_query(chunk: &mut Vec<u8>) -> Option<&'static [u8]> {
    const QUERY: &[u8] = b"\x1b[6n";
    let at = find(chunk, QUERY)?;
    chunk.drain(at..at + QUERY.len());
    Some(b"\x1b[1;1R")
}

#[derive(Clone, Copy)]
pub struct Limits {
    /// Bytes in one `pty:output`.
    pub batch: usize,
    /// Unsent bytes at which the PTY stops being read.
    pub queue: usize,
    /// Sent and unacknowledged bytes at which sending stops.
    pub in_flight: usize,
    /// How long without an acknowledgement before the window is forgiven: a
    /// reload or a dead page must not freeze a program for good.
    pub ack_stall: Duration,
    /// How long to hold the first output for a page that never says it is
    /// ready for this pane.
    pub attach_timeout: Duration,
    /// How long after the shell exited to wait for an end of output that does
    /// not come.
    pub exit_drain: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            batch: BATCH_MAX_BYTES,
            queue: QUEUE_MAX_BYTES,
            in_flight: QUEUE_MAX_BYTES,
            ack_stall: Duration::from_secs(5),
            attach_timeout: Duration::from_secs(5),
            exit_drain: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Step {
    Output(Vec<u8>),
    /// Last step of a pane, after all of its output.
    Exit(Option<u32>),
}

struct State {
    queue: VecDeque<u8>,
    in_flight: usize,
    /// When sending stopped at the mark, or the page last acknowledged.
    waiting_since: Instant,
    pushed_at: Instant,
    attached: bool,
    closing: bool,
    ended: bool,
    exit: Option<(Option<u32>, Instant)>,
}

/// One pane's output between the thread that reads the PTY, the thread that
/// watches the shell, and the one thread that emits for the pane.
pub struct Flow {
    limits: Limits,
    created: Instant,
    state: Mutex<State>,
    changed: Condvar,
}

impl Flow {
    pub fn new(limits: Limits) -> Self {
        let now = Instant::now();
        Flow {
            limits,
            created: now,
            state: Mutex::new(State {
                queue: VecDeque::new(),
                in_flight: 0,
                waiting_since: now,
                pushed_at: now,
                attached: false,
                closing: false,
                ended: false,
                exit: None,
            }),
            changed: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state());
        self.changed.notify_all();
    }

    /// From the reader. Blocks while the backlog is full, which leaves the
    /// bytes in the PTY pipe and throttles the program.
    pub fn push(&self, chunk: Vec<u8>) {
        let mut state = self.state();
        while !state.closing && state.queue.len() >= self.limits.queue {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.closing {
            return;
        }
        state.queue.extend(chunk);
        state.pushed_at = Instant::now();
        drop(state);
        self.changed.notify_all();
    }

    /// From the reader: the PTY closed.
    pub fn end_of_output(&self) {
        self.update(|state| state.ended = true);
    }

    /// From the watcher: the shell exited.
    pub fn exited(&self, code: Option<u32>) {
        self.update(|state| state.exit = Some((code, Instant::now())));
    }

    /// The page knows this pane and takes its output.
    pub fn attach(&self) {
        self.update(|state| state.attached = true);
    }

    /// The page took `bytes` of output; it knows the pane too.
    pub fn ack(&self, bytes: usize) {
        self.update(|state| {
            state.attached = true;
            state.in_flight = state.in_flight.saturating_sub(bytes);
            state.waiting_since = Instant::now();
        });
    }

    /// The pane is being killed: nobody wants the rest of its output, and
    /// nothing may wait for the page any more.
    pub fn close(&self) {
        self.update(|state| {
            state.closing = true;
            state.queue = VecDeque::new();
        });
    }

    /// From the emitter: wait for the next thing to send.
    pub fn next(&self) -> Step {
        let mut state = self.state();
        loop {
            let now = Instant::now();
            let attach_at = self.created + self.limits.attach_timeout;
            if state.closing || now >= attach_at {
                state.attached = true;
            }
            // When to look again if nothing changes first.
            let wake = if !state.attached {
                Some(attach_at)
            } else if !state.queue.is_empty() {
                let stalled_at = state.waiting_since + self.limits.ack_stall;
                if state.in_flight >= self.limits.in_flight && now >= stalled_at {
                    state.in_flight = 0;
                }
                if state.in_flight < self.limits.in_flight {
                    let count = state.queue.len().min(self.limits.batch);
                    let batch = state.queue.drain(..count).collect();
                    state.in_flight += count;
                    if state.in_flight >= self.limits.in_flight {
                        // The stall clock starts when sending stops.
                        state.waiting_since = now;
                    }
                    drop(state);
                    self.changed.notify_all();
                    return Step::Output(batch);
                }
                Some(stalled_at)
            } else if let Some((code, at)) = state.exit {
                let give_up = at.max(state.pushed_at) + self.limits.exit_drain;
                if state.ended || now >= give_up {
                    return Step::Exit(code);
                }
                Some(give_up)
            } else {
                None
            };
            let pause = wake.map_or(Duration::from_secs(3600), |at| {
                at.saturating_duration_since(now)
            });
            state = self
                .changed
                .wait_timeout(state, pause)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_utf8_sequence_split_at_every_byte_survives() {
        let text = "a ti\u{1ebf}ng Vi\u{1ec7}t \u{1f680} \u{4e2d} z";
        let bytes = text.as_bytes();
        for cut in 0..=bytes.len() {
            let mut decoder = Utf8Stream::default();
            let mut out = decoder.decode(&bytes[..cut]);
            assert!(!out.contains('\u{fffd}'), "cut {cut}");
            out.push_str(&decoder.decode(&bytes[cut..]));
            out.push_str(&decoder.flush());
            assert_eq!(out, text, "cut {cut}");
        }
        let mut decoder = Utf8Stream::default();
        let mut out: String = bytes.iter().map(|b| decoder.decode(&[*b])).collect();
        out.push_str(&decoder.flush());
        assert_eq!(out, text);
    }

    #[test]
    fn invalid_bytes_become_replacement_characters_and_a_cut_tail_is_flushed() {
        let mut decoder = Utf8Stream::default();
        assert_eq!(decoder.decode(b"a\xffb\xc3("), "a\u{fffd}b\u{fffd}(");
        assert_eq!(decoder.decode(b"x\xe1\xba"), "x");
        assert_eq!(decoder.flush(), "\u{fffd}");
        assert_eq!(decoder.flush(), "");
    }

    #[test]
    fn prompt_ready_and_cwd_are_read_across_chunk_boundaries() {
        let stream =
            "x\u{1b}]133;A\u{7}\u{1b}]9;9;\"C:\\Users\\a b\"\u{7}PS> \u{1b}]133;B\u{1b}\\y";
        let expected = vec![
            ShellEvent::CurrentDirectory("C:\\Users\\a b".into()),
            ShellEvent::PromptReady,
        ];
        for cut in 0..=stream.len() {
            let mut parser = ShellIntegration::default();
            let mut events = parser.parse(&stream[..cut]);
            events.extend(parser.parse(&stream[cut..]));
            assert_eq!(events, expected, "cut {cut}");
        }
    }

    #[test]
    fn an_unterminated_osc_cannot_grow_without_bound() {
        let mut parser = ShellIntegration::default();
        assert!(parser.parse("\u{1b}]9;9;").is_empty());
        for _ in 0..40 {
            assert!(parser.parse(&"a".repeat(8 * 1024)).is_empty());
        }
        assert!(parser.pending_len() <= 128 * 1024);
        assert_eq!(
            parser.parse("\u{7}\u{1b}]133;B\u{7}"),
            vec![ShellEvent::PromptReady]
        );
    }

    #[test]
    fn network_and_relative_candidates_never_reach_the_filesystem() {
        for refused in [
            r"\\host\share",
            "//host/share",
            r"\\?\C:\x",
            r"\/host",
            "  \\\\host\\s",
        ] {
            assert!(has_rejected_root(refused), "{refused}");
            assert!(!is_probable_cwd(refused), "{refused}");
        }
        assert!(!is_probable_cwd("relative\\path"));
        assert!(!is_probable_cwd("C:relative"));
    }

    /// Windows reaches the network through more spellings than two leading
    /// separators, so only a drive-letter path is probed.
    #[cfg(windows)]
    #[test]
    fn only_a_drive_path_is_probed_on_windows() {
        for refused in [
            r"\??\UNC\h\s",
            r"\??\C:\x",
            r"\Device\Mup\h\s",
            r"\x",
            "/x",
            r"1:\x",
        ] {
            assert!(has_rejected_root(refused), "{refused}");
            assert!(!is_probable_cwd(refused), "{refused}");
        }
        for probed in [r"C:\x", "d:/x", "  C:\\x  "] {
            assert!(is_probable_cwd(probed), "{probed}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn an_absolute_path_is_probed_elsewhere() {
        assert!(is_probable_cwd("/x"));
    }

    #[test]
    fn the_last_existing_directory_wins_among_the_last_eight() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().to_string_lossy().into_owned();
        let missing = format!("{real}\\nope");
        assert_eq!(
            validate_cwd_candidates(&[real.clone(), missing.clone()]),
            Some(real.clone())
        );
        let mut many = vec![real.clone()];
        many.extend(std::iter::repeat_n(missing, 8));
        assert_eq!(validate_cwd_candidates(&many), None);
    }

    #[test]
    fn the_startup_cursor_query_is_answered_by_the_host_and_removed() {
        let mut chunk = b"\x1b[6nhello".to_vec();
        assert_eq!(answer_startup_query(&mut chunk), Some(&b"\x1b[1;1R"[..]));
        assert_eq!(chunk, b"hello");
        let mut plain = b"hello".to_vec();
        assert_eq!(answer_startup_query(&mut plain), None);
        assert_eq!(plain, b"hello");
    }

    fn limits() -> Limits {
        Limits {
            batch: 4,
            queue: 16,
            in_flight: 8,
            ack_stall: Duration::from_secs(30),
            attach_timeout: Duration::from_secs(30),
            exit_drain: Duration::from_secs(30),
        }
    }

    /// `next` on another thread, so a test can see that it is waiting.
    fn steps(flow: &Arc<Flow>) -> mpsc::Receiver<Step> {
        let (sender, receiver) = mpsc::channel();
        let flow = flow.clone();
        std::thread::spawn(move || loop {
            let step = flow.next();
            let last = matches!(step, Step::Exit(_));
            if sender.send(step).is_err() || last {
                return;
            }
        });
        receiver
    }

    fn quiet(receiver: &mpsc::Receiver<Step>) -> bool {
        receiver.recv_timeout(Duration::from_millis(100)).is_err()
    }

    fn take(receiver: &mpsc::Receiver<Step>) -> Step {
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("a step")
    }

    #[test]
    fn output_waits_for_the_page_and_always_precedes_exit() {
        let flow = Arc::new(Flow::new(limits()));
        flow.push(b"abcdef".to_vec());
        flow.exited(Some(3));
        flow.end_of_output();
        let out = steps(&flow);
        assert!(quiet(&out), "nothing before the page attached");
        flow.attach();
        assert_eq!(take(&out), Step::Output(b"abcd".to_vec()));
        assert_eq!(take(&out), Step::Output(b"ef".to_vec()));
        assert_eq!(take(&out), Step::Exit(Some(3)));
    }

    #[test]
    fn exit_waits_for_the_end_of_output() {
        let flow = Arc::new(Flow::new(limits()));
        flow.attach();
        flow.exited(Some(0));
        let out = steps(&flow);
        assert!(quiet(&out));
        flow.push(b"tail".to_vec());
        assert_eq!(take(&out), Step::Output(b"tail".to_vec()));
        flow.end_of_output();
        assert_eq!(take(&out), Step::Exit(Some(0)));
    }

    #[test]
    fn unacknowledged_output_stops_at_the_high_water_mark() {
        let flow = Arc::new(Flow::new(limits()));
        flow.attach();
        flow.push(b"0123456789ab".to_vec());
        let out = steps(&flow);
        assert_eq!(take(&out), Step::Output(b"0123".to_vec()));
        assert_eq!(take(&out), Step::Output(b"4567".to_vec()));
        assert!(quiet(&out));
        flow.ack(4);
        assert_eq!(take(&out), Step::Output(b"89ab".to_vec()));
    }

    #[test]
    fn a_page_that_stops_acknowledging_does_not_stop_the_pane_forever() {
        let flow = Arc::new(Flow::new(Limits {
            ack_stall: Duration::from_millis(150),
            attach_timeout: Duration::from_millis(150),
            ..limits()
        }));
        flow.push(b"0123456789ab".to_vec());
        let started = Instant::now();
        let out = steps(&flow);
        assert_eq!(take(&out), Step::Output(b"0123".to_vec()));
        assert!(
            started.elapsed() >= Duration::from_millis(150),
            "attach timeout"
        );
        assert_eq!(take(&out), Step::Output(b"4567".to_vec()));
        assert_eq!(take(&out), Step::Output(b"89ab".to_vec()));
        assert!(started.elapsed() >= Duration::from_millis(300), "ack stall");
    }

    #[test]
    fn the_stall_clock_starts_when_sending_stops() {
        let flow = Arc::new(Flow::new(Limits {
            ack_stall: Duration::from_millis(400),
            ..limits()
        }));
        flow.attach();
        let out = steps(&flow);
        flow.push(b"0123".to_vec());
        take(&out);
        // Unacknowledged, but under the mark: no clock is running yet.
        std::thread::sleep(Duration::from_millis(450));
        flow.push(b"456789ab".to_vec());
        assert_eq!(take(&out), Step::Output(b"4567".to_vec()));
        assert!(quiet(&out), "the page was just given the last batch");
        assert_eq!(take(&out), Step::Output(b"89ab".to_vec()));
    }

    #[test]
    fn a_full_queue_blocks_the_reader_and_closing_releases_it() {
        let flow = Arc::new(Flow::new(limits()));
        flow.push(vec![0; 16]);
        let (sender, pushed) = mpsc::channel();
        let reader = flow.clone();
        std::thread::spawn(move || {
            reader.push(vec![1; 4]);
            sender.send(()).unwrap();
            reader.push(vec![2; 1024]);
            sender.send(()).unwrap();
        });
        assert!(pushed.recv_timeout(Duration::from_millis(100)).is_err());
        // No attach, no acknowledgement: closing alone must free the reader.
        flow.close();
        pushed.recv_timeout(Duration::from_secs(5)).unwrap();
        pushed.recv_timeout(Duration::from_secs(5)).unwrap();
        flow.exited(Some(1));
        flow.end_of_output();
        let out = steps(&flow);
        assert_eq!(
            take(&out),
            Step::Exit(Some(1)),
            "a closed pane's output is discarded"
        );
    }

    #[test]
    fn output_that_never_ends_after_exit_is_given_up() {
        let flow = Arc::new(Flow::new(Limits {
            exit_drain: Duration::from_millis(100),
            ..limits()
        }));
        flow.attach();
        flow.exited(None);
        assert_eq!(take(&steps(&flow)), Step::Exit(None));
    }
}
