//! Bytes on their way to the PTY: the user's input and the emulator's replies,
//! in one ordered queue that never blocks the sender.

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};

struct Chunk {
    bytes: Vec<u8>,
    /// What this chunk holds of the reply budget; zero for input.
    reserved: usize,
}

#[derive(Clone)]
pub(super) struct InputSender {
    chunks: mpsc::Sender<Chunk>,
    queued_replies: Arc<AtomicUsize>,
    reply_budget: usize,
}

pub(super) struct InputQueue {
    chunks: mpsc::Receiver<Chunk>,
    queued_replies: Arc<AtomicUsize>,
}

/// Any program can print queries faster than anything reads the answers, so
/// unwritten replies are limited to `reply_budget` bytes.
pub(super) fn input_queue(reply_budget: usize) -> (InputSender, InputQueue) {
    let (sender, receiver) = mpsc::channel();
    let queued_replies = Arc::new(AtomicUsize::new(0));
    (
        InputSender {
            chunks: sender,
            queued_replies: queued_replies.clone(),
            reply_budget,
        },
        InputQueue {
            chunks: receiver,
            queued_replies,
        },
    )
}

impl InputSender {
    /// Queues the user's input. False once the writer is gone.
    pub(super) fn send(&self, bytes: Vec<u8>) -> bool {
        self.chunks.send(Chunk { bytes, reserved: 0 }).is_ok()
    }

    /// Queues a reply from the emulator, or drops it whole when the budget is
    /// spent. False if it was not queued.
    pub(super) fn reply(&self, bytes: Vec<u8>) -> bool {
        let length = bytes.len();
        let reserve = |queued: usize| {
            queued
                .checked_add(length)
                .filter(|total| *total <= self.reply_budget)
        };
        if self
            .queued_replies
            .try_update(Ordering::SeqCst, Ordering::SeqCst, reserve)
            .is_err()
        {
            return false;
        }
        self.chunks
            .send(Chunk {
                bytes,
                reserved: length,
            })
            .is_ok()
    }
}

impl InputQueue {
    /// Writes until every sender is gone or a write fails.
    pub(super) fn write_to(self, mut writer: impl Write) {
        for chunk in self.chunks {
            if writer
                .write_all(&chunk.bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                break;
            }
            self.queued_replies
                .fetch_sub(chunk.reserved, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::input_queue;

    /// A PTY nobody reads from until the test opens the gate.
    struct Stalled {
        gate: mpsc::Receiver<()>,
        open: bool,
        written: mpsc::Sender<Vec<u8>>,
    }

    impl Write for Stalled {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if !self.open {
                let _ = self.gate.recv();
                self.open = true;
            }
            let _ = self.written.send(bytes.to_vec());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn replies_past_the_budget_are_dropped_and_input_never_is() {
        let (sender, queue) = input_queue(10);
        assert!(sender.reply(vec![b'a'; 6]));
        assert!(!sender.reply(vec![b'b'; 5]), "a reply is dropped whole");
        assert!(sender.reply(vec![b'c'; 4]));
        for _ in 0..1000 {
            assert!(!sender.reply(vec![b'd']));
        }
        assert!(sender.send(vec![b'u'; 100]));
        drop(sender);

        let mut written = Vec::new();
        queue.write_to(&mut written);
        let expected = [vec![b'a'; 6], vec![b'c'; 4], vec![b'u'; 100]].concat();
        assert_eq!(written, expected);
    }

    #[test]
    fn writing_a_reply_frees_its_share_of_the_budget() {
        let (sender, queue) = input_queue(4);
        let (open, gate) = mpsc::channel();
        let (written, output) = mpsc::channel();
        let writer = thread::spawn(move || {
            queue.write_to(Stalled {
                gate,
                open: false,
                written,
            })
        });

        assert!(sender.reply(vec![b'a'; 4]));
        // Taken by the writer or not, it is not written yet.
        thread::sleep(Duration::from_millis(50));
        assert!(!sender.reply(vec![b'b'; 4]));

        open.send(()).unwrap();
        assert_eq!(
            output.recv_timeout(Duration::from_secs(5)).unwrap(),
            b"aaaa"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sender.reply(vec![b'c'; 4]) {
            assert!(Instant::now() < deadline, "the budget was never released");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            output.recv_timeout(Duration::from_secs(5)).unwrap(),
            b"cccc"
        );

        drop(sender);
        writer.join().unwrap();
    }

    #[test]
    fn sending_fails_once_the_writer_is_gone() {
        let (sender, queue) = input_queue(4);
        drop(queue);
        assert!(!sender.send(vec![b'a']));
        assert!(!sender.reply(vec![b'a']));
    }
}
