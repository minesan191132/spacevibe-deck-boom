//! Checking the directories a shell reports, off the thread that sends its
//! output: a drive letter can be a network share or a sleeping disk, and asking
//! about it can take half a minute.

use std::io::Result;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use super::stream::{is_probable_cwd, MAX_CWD_PROBES};

#[derive(Default)]
struct Slot {
    /// The newest candidates not yet looked at.
    pending: Vec<String>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    slot: Mutex<Slot>,
    changed: Condvar,
}

impl Shared {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next candidates, or `None` once the pane is gone.
    fn take(&self) -> Option<Vec<String>> {
        let mut slot = self.slot();
        while slot.pending.is_empty() && !slot.closed {
            slot = self
                .changed
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
        (!slot.closed).then(|| std::mem::take(&mut slot.pending))
    }
}

/// One pane's probe thread. Dropping it lets the thread end; it is never
/// waited for.
pub struct CwdProbe {
    shared: Arc<Shared>,
}

impl CwdProbe {
    /// `validate` picks the directory to believe from a batch of candidates;
    /// `found` receives it.
    pub fn start(
        name: String,
        mut validate: impl FnMut(&[String]) -> Option<String> + Send + 'static,
        mut found: impl FnMut(String) + Send + 'static,
    ) -> Result<CwdProbe> {
        let shared = Arc::new(Shared::default());
        let theirs = shared.clone();
        thread::Builder::new().name(name).spawn(move || {
            let mut last: Option<String> = None;
            while let Some(candidates) = theirs.take() {
                // A prompt that has not moved asks nothing of the disk.
                if candidates.last().map(|c| c.trim()) == last.as_deref() {
                    continue;
                }
                if let Some(directory) = validate(&candidates) {
                    last = Some(directory.clone());
                    found(directory);
                }
            }
        })?;
        Ok(CwdProbe { shared })
    }

    /// Queue candidates, oldest first. Never waits for a probe.
    pub fn submit(&self, candidates: Vec<String>) {
        let mut slot = self.shared.slot();
        slot.pending
            .extend(candidates.into_iter().filter(|c| is_probable_cwd(c)));
        let excess = slot.pending.len().saturating_sub(MAX_CWD_PROBES);
        slot.pending.drain(..excess);
        drop(slot);
        self.shared.changed.notify_one();
    }
}

impl Drop for CwdProbe {
    fn drop(&mut self) {
        self.shared.slot().closed = true;
        self.shared.changed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    use super::*;

    fn path(name: &str) -> String {
        if cfg!(windows) {
            format!(r"C:\{name}")
        } else {
            format!("/{name}")
        }
    }

    /// A probe whose every validation waits to be let through.
    fn gated() -> (
        CwdProbe,
        Receiver<Vec<String>>,
        Sender<()>,
        Receiver<String>,
    ) {
        let (asked, batches) = mpsc::channel();
        let (open, gate) = mpsc::channel();
        let (found, answers) = mpsc::channel();
        let probe = CwdProbe::start(
            "probe".into(),
            move |candidates| {
                let _ = asked.send(candidates.to_vec());
                let _ = gate.recv();
                candidates.last().cloned()
            },
            move |directory| {
                let _ = found.send(directory);
            },
        )
        .unwrap();
        (probe, batches, open, answers)
    }

    const PATIENCE: Duration = Duration::from_secs(5);

    #[test]
    fn a_slow_disk_holds_no_caller_and_only_the_newest_wait() {
        let (probe, batches, open, answers) = gated();
        probe.submit(vec![path("first")]);
        assert_eq!(batches.recv_timeout(PATIENCE).unwrap(), [path("first")]);
        // The probe is stuck. Submitting returns all the same.
        for number in 0..100 {
            probe.submit(vec![path(&number.to_string()), "relative".into()]);
        }
        open.send(()).unwrap();
        assert_eq!(answers.recv_timeout(PATIENCE).unwrap(), path("first"));
        let newest: Vec<_> = (92..100).map(|n| path(&n.to_string())).collect();
        assert_eq!(batches.recv_timeout(PATIENCE).unwrap(), newest);
        open.send(()).unwrap();
        assert_eq!(answers.recv_timeout(PATIENCE).unwrap(), path("99"));
    }

    #[test]
    fn the_directory_already_believed_is_not_probed_again() {
        let (probe, batches, open, answers) = gated();
        probe.submit(vec![path("here")]);
        batches.recv_timeout(PATIENCE).unwrap();
        open.send(()).unwrap();
        answers.recv_timeout(PATIENCE).unwrap();
        probe.submit(vec![path("here")]);
        assert!(batches.recv_timeout(Duration::from_millis(200)).is_err());
        probe.submit(vec![path("there")]);
        assert_eq!(batches.recv_timeout(PATIENCE).unwrap(), [path("there")]);
    }
}
