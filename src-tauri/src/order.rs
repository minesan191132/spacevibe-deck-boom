//! Call order. Tauri sends every `invoke` on Windows as its own
//! custom-protocol `fetch`, and WebView2 promises no order between them, while
//! terminal input is nothing but order. `bridge.js` numbers every call of a
//! document; this releases them in that order.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long a missing number may hold back the ones after it. A call that was
/// never delivered must not stall terminal input for good.
pub const GAP_TIMEOUT: Duration = Duration::from_millis(500);

/// Documents remembered as replaced, so their late calls are dropped.
const RETIRED_MAX: usize = 16;

pub struct Accepted<T> {
    /// The window loaded a new document: whatever the old one owned is
    /// unreachable.
    pub new_document: bool,
    pub ready: Vec<T>,
}

/// One window's reorder buffer.
pub struct Sequencer<T> {
    epoch: Option<String>,
    retired: Vec<String>,
    next: u64,
    held: BTreeMap<u64, T>,
    gap_since: Option<Instant>,
}

impl<T> Default for Sequencer<T> {
    fn default() -> Self {
        Sequencer {
            epoch: None,
            retired: Vec::new(),
            next: 0,
            held: BTreeMap::new(),
            gap_since: None,
        }
    }
}

impl<T> Sequencer<T> {
    /// `epoch` names the document that sent the call, `seq` counts its calls
    /// from zero.
    pub fn accept(&mut self, epoch: &str, seq: u64, item: T, now: Instant) -> Accepted<T> {
        let mut accepted = Accepted {
            new_document: false,
            ready: Vec::new(),
        };
        if self.retired.iter().any(|old| old == epoch) {
            return accepted;
        }
        if self.epoch.as_deref() != Some(epoch) {
            if let Some(old) = self.epoch.replace(epoch.to_string()) {
                accepted.new_document = true;
                self.retired.push(old);
                if self.retired.len() > RETIRED_MAX {
                    self.retired.remove(0);
                }
            }
            self.next = 0;
            self.held.clear();
            self.gap_since = None;
        }
        if seq < self.next {
            // Given up on earlier; late is better than lost.
            accepted.ready.push(item);
            return accepted;
        }
        self.held.insert(seq, item);
        accepted.ready = self.release(now);
        accepted
    }

    /// Skip a gap that has lasted `GAP_TIMEOUT`.
    pub fn expire(&mut self, now: Instant) -> Vec<T> {
        if self.deadline().is_none_or(|at| now < at) {
            return Vec::new();
        }
        if let Some(first) = self.held.keys().next() {
            self.next = *first;
        }
        // The gap behind this one gets its own time.
        self.gap_since = None;
        self.release(now)
    }

    /// When `expire` next has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        self.gap_since.map(|since| since + GAP_TIMEOUT)
    }

    fn release(&mut self, now: Instant) -> Vec<T> {
        let mut ready = Vec::new();
        while let Some(item) = self.held.remove(&self.next) {
            ready.push(item);
            self.next += 1;
        }
        self.gap_since = match self.gap_since {
            _ if self.held.is_empty() => None,
            // The same gap keeps its clock; progress starts a new one.
            Some(since) if ready.is_empty() => Some(since),
            _ => Some(now),
        };
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(queue: &mut Sequencer<u64>, epoch: &str, seq: u64, now: Instant) -> Vec<u64> {
        queue.accept(epoch, seq, seq, now).ready
    }

    #[test]
    fn calls_are_released_in_the_order_the_page_made_them() {
        let mut queue = Sequencer::default();
        let now = Instant::now();
        assert_eq!(feed(&mut queue, "a", 2, now), Vec::<u64>::new());
        assert_eq!(feed(&mut queue, "a", 1, now), Vec::<u64>::new());
        assert_eq!(feed(&mut queue, "a", 0, now), vec![0, 1, 2]);
        assert_eq!(feed(&mut queue, "a", 3, now), vec![3]);
        assert_eq!(queue.deadline(), None);
    }

    #[test]
    fn a_lost_number_stalls_only_until_the_gap_times_out() {
        let mut queue = Sequencer::default();
        let now = Instant::now();
        assert_eq!(feed(&mut queue, "a", 0, now), vec![0]);
        assert!(feed(&mut queue, "a", 2, now).is_empty());
        assert!(feed(&mut queue, "a", 3, now).is_empty());
        assert_eq!(queue.deadline(), Some(now + GAP_TIMEOUT));
        assert!(queue.expire(now + GAP_TIMEOUT / 2).is_empty());
        assert_eq!(queue.expire(now + GAP_TIMEOUT), vec![2, 3]);
        assert_eq!(queue.deadline(), None);
        // The straggler is late, not lost: it still runs.
        assert_eq!(feed(&mut queue, "a", 1, now), vec![1]);
        assert_eq!(feed(&mut queue, "a", 4, now), vec![4]);
    }

    #[test]
    fn a_second_gap_gets_its_own_time() {
        let mut queue = Sequencer::default();
        let now = Instant::now();
        assert!(feed(&mut queue, "a", 1, now).is_empty());
        let later = now + GAP_TIMEOUT / 2;
        assert!(feed(&mut queue, "a", 3, later).is_empty());
        assert_eq!(feed(&mut queue, "a", 0, later), vec![0, 1]);
        assert_eq!(queue.deadline(), Some(later + GAP_TIMEOUT));
        assert_eq!(queue.expire(later + GAP_TIMEOUT), vec![3]);
    }

    #[test]
    fn a_new_document_starts_over_and_the_old_ones_stragglers_are_dropped() {
        let mut queue = Sequencer::default();
        let now = Instant::now();
        assert!(
            !queue.accept("a", 0, 0, now).new_document,
            "the first document replaces none"
        );
        assert!(feed(&mut queue, "a", 5, now).is_empty());
        let fresh = queue.accept("b", 0, 10, now);
        assert!(fresh.new_document);
        assert_eq!(fresh.ready, vec![10]);
        let straggler = queue.accept("a", 1, 1, now);
        assert!(!straggler.new_document);
        assert!(straggler.ready.is_empty());
        assert_eq!(queue.deadline(), None);
        assert_eq!(feed(&mut queue, "b", 1, now), vec![1]);
    }
}
