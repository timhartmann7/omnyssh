//! Global SFTP transfer queue (issue #12).
//!
//! A host can only run one SFTP operation at a time — [`SftpManager`] serialises
//! its commands on a single background task. When the user queues several files
//! from the file panels, each transfer is fired immediately and they race for the
//! manager's channel with no ordering, no visibility and no retry story.
//!
//! [`TransferQueue`] is the missing layer: an ordered list of transfers per SFTP
//! session with a strict "at most one active" rule. The GUI pops items through
//! [`TransferQueue::next`], dispatches them as `SftpCommand`s, and reports outcomes
//! back via [`TransferQueue::report`]; a failed item can be retried (bounded) or
//! skipped, and the queue keeps moving until it drains.
//!
//! This module is deliberately transport-free: it owns no SSH state and emits no
//! events. The GUI bridge in `commands/sftp.rs` translates between queue items and
//! `SftpCommand`s, and forwards progress/done events for the active item only.

use serde::{Deserialize, Serialize};

/// Lifecycle of a queued transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferState {
    /// Waiting for its turn (the active slot is free or taken by another item).
    Queued,
    /// Currently dispatched to the SFTP manager.
    Active,
    /// Finished successfully.
    Done,
    /// Failed; eligible for retry while `attempt < max_attempts`.
    Failed,
    /// Removed from the queue by the user or by an unrecoverable failure.
    Cancelled,
}

/// Direction of a queued transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferDirection {
    /// Remote → local.
    Download,
    /// Local → remote.
    Upload,
}

/// One unit of work in the queue: a single file or a whole directory tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    /// Stable id; assigned by [`TransferQueue::enqueue`] from its counter.
    pub id: u64,
    /// The SFTP session (tab) this transfer belongs to; the GUI resolves it back
    /// when a `SftpOpDone` event arrives stamped with the same id.
    pub session_id: u64,
    /// Human-readable label for the queue UI ("upload /path/to/file").
    pub label: String,
    pub direction: TransferDirection,
    /// Source path (remote for downloads, local for uploads).
    pub source: String,
    /// Destination path (local for downloads, remote for uploads).
    pub target: String,
    pub state: TransferState,
    /// Attempts made so far; a fresh item is at 0.
    pub attempt: u32,
    /// Retry budget for transient failures (default 3).
    pub max_attempts: u32,
    /// Error message of the latest failed attempt, if any.
    pub last_error: Option<String>,
    /// True from the moment [`TransferQueue::activate_next`] dispatches this item until
    /// [`TransferQueue::report`] processes its completion (#35). An in-flight item —
    /// including one the user just cancelled while active — still owes a `SftpOpDone`,
    /// so [`TransferQueue::clear_finished`] must retain it; dropping it early makes the
    /// late completion unroutable and stalls the session's queue.
    #[serde(default)]
    pub in_flight: bool,
}

impl QueueItem {
    /// A queued item with the default retry budget.
    fn new(
        id: u64,
        session_id: u64,
        label: String,
        direction: TransferDirection,
        source: String,
        target: String,
    ) -> Self {
        Self {
            id,
            session_id,
            label,
            direction,
            source,
            target,
            state: TransferState::Queued,
            attempt: 0,
            max_attempts: 3,
            last_error: None,
            in_flight: false,
        }
    }

    /// True while the item still needs dispatching (queued or awaiting retry).
    pub fn is_pending(&self) -> bool {
        matches!(self.state, TransferState::Queued | TransferState::Failed)
    }
}

/// Ordered transfer queue for one SFTP session.
///
/// Invariants:
/// - at most one item is [`TransferState::Active`];
/// - ids are unique and monotonic;
/// - `Done`/`Cancelled` items are retained for history until [`Self::clear_finished`].
#[derive(Debug, Clone, Default)]
pub struct TransferQueue {
    items: Vec<QueueItem>,
    next_id: u64,
}

impl TransferQueue {
    /// An empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a transfer for `session_id` at the tail and return its id.
    pub fn enqueue(
        &mut self,
        session_id: u64,
        label: String,
        direction: TransferDirection,
        source: String,
        target: String,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.items.push(QueueItem::new(
            id, session_id, label, direction, source, target,
        ));
        id
    }

    /// All items in queue order (queued first by insertion, then history).
    pub fn items(&self) -> &[QueueItem] {
        &self.items
    }

    /// The items belonging to one SFTP session, in queue order. Used when a tab
    /// closes: every queued item of that session is cancelled.
    pub fn items_for_session(&self, session_id: u64) -> Vec<&QueueItem> {
        self.items
            .iter()
            .filter(|i| i.session_id == session_id)
            .collect()
    }

    /// The item currently dispatched, if any.
    pub fn active(&self) -> Option<&QueueItem> {
        self.items.iter().find(|i| i.state == TransferState::Active)
    }

    /// Mark the head-of-line pending item of `session_id` as [`TransferState::Active`]
    /// and return its id, or `None` when the session already has an active item or
    /// has nothing pending. The manager runs one transfer per session at a time, so
    /// activation is scoped to the session.
    pub fn activate_next(&mut self, session_id: u64) -> Option<u64> {
        if self
            .items
            .iter()
            .any(|i| i.session_id == session_id && i.state == TransferState::Active)
        {
            return None;
        }
        let item = self
            .items
            .iter_mut()
            .find(|i| i.session_id == session_id && i.is_pending())?;
        item.state = TransferState::Active;
        item.in_flight = true;
        Some(item.id)
    }

    /// Report the outcome of the active item.
    ///
    /// - `Ok(())` → [`TransferState::Done`].
    /// - `Err(msg)` → [`TransferState::Failed`] when retries remain (the item stays in
    ///   the session's pending pool; call [`Self::activate_next`] to re-dispatch it),
    ///   otherwise [`TransferState::Cancelled`] with the error kept for history.
    pub fn report(&mut self, id: u64, result: Result<(), String>) -> TransferState {
        // Reporting an id that is not active (already finished, cancelled, or never
        // queued) is a no-op from the GUI's perspective — it must not panic.
        {
            let Some(item) = self
                .items
                .iter_mut()
                .find(|i| i.id == id && i.state == TransferState::Active)
            else {
                // A user-cancelled active item still owes its completion (#35). When that
                // late report finally arrives, drop the in-flight marker so a later
                // `clear_finished` may remove it; the state stays `Cancelled`.
                if let Some(item) = self
                    .items
                    .iter_mut()
                    .find(|i| i.id == id && i.state == TransferState::Cancelled && i.in_flight)
                {
                    item.in_flight = false;
                }
                return TransferState::Cancelled;
            };
            item.in_flight = false;
            match result {
                Ok(()) => item.state = TransferState::Done,
                Err(msg) => {
                    item.attempt += 1;
                    item.last_error = Some(msg);
                    item.state = if item.attempt < item.max_attempts {
                        TransferState::Failed
                    } else {
                        TransferState::Cancelled
                    };
                }
            }
            item.state
        }
    }

    /// Drop one item from the queue (user cancel). Active items are cancelled, not
    /// deleted: the manager still owes a completion for them.
    pub fn cancel(&mut self, id: u64) -> bool {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            match item.state {
                TransferState::Active => item.state = TransferState::Cancelled,
                TransferState::Done | TransferState::Cancelled => return false,
                _ => {
                    self.items.retain(|i| i.id != id);
                    return true;
                }
            }
            true
        } else {
            false
        }
    }

    /// Manually retry one item whose budget is exhausted (state [`TransferState::Cancelled`]).
    /// Resets the attempt counter and puts it back in its session's pending pool.
    /// Returns false for unknown ids or items that are not cancelled.
    pub fn retry(&mut self, id: u64) -> bool {
        let Some(item) = self.items.iter_mut().find(|i| i.id == id) else {
            return false;
        };
        if item.state != TransferState::Cancelled {
            return false;
        }
        item.attempt = 0;
        item.last_error = None;
        item.state = TransferState::Queued;
        true
    }

    /// Remove finished items (`Done`/`Cancelled`) from history.
    ///
    /// Items still in flight (#35) are retained even when terminal: a cancelled active
    /// transfer has not reported yet, and its item must stay routable so the late
    /// completion can advance the session's queue instead of stalling it.
    pub fn clear_finished(&mut self) {
        self.items.retain(|i| {
            !matches!(i.state, TransferState::Done | TransferState::Cancelled) || i.in_flight
        });
    }

    /// True when no item is queued or awaiting retry (finished items may remain).
    pub fn is_idle(&self) -> bool {
        !self
            .items
            .iter()
            .any(|i| i.is_pending() || i.state == TransferState::Active)
    }

    /// Number of items still needing dispatch.
    pub fn pending_count(&self) -> usize {
        self.items.iter().filter(|i| i.is_pending()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue_with_two() -> TransferQueue {
        let mut q = TransferQueue::new();
        q.enqueue(
            1,
            "download a".into(),
            TransferDirection::Download,
            "/remote/a.txt".into(),
            "/local/a.txt".into(),
        );
        q.enqueue(
            1,
            "upload b".into(),
            TransferDirection::Upload,
            "/local/b.txt".into(),
            "/remote/b.txt".into(),
        );
        q
    }

    #[test]
    fn enqueue_assigns_monotonic_ids() {
        let mut q = TransferQueue::new();
        let a = q.enqueue(
            1,
            "dl1".into(),
            TransferDirection::Download,
            "r1".into(),
            "l1".into(),
        );
        let b = q.enqueue(
            1,
            "ul2".into(),
            TransferDirection::Upload,
            "r2".into(),
            "l2".into(),
        );
        assert_eq!(a, 0);
        assert_eq!(b, 1);
        assert_eq!(q.items().len(), 2);
        assert!(!q.is_idle());
    }

    #[test]
    fn activate_next_takes_head_and_blocks_second_activation() {
        let mut q = queue_with_two();
        let id = q.activate_next(1).unwrap();
        assert_eq!(id, 0);
        assert_eq!(q.active().map(|i| i.id), Some(0));
        // Second activation must fail while one is active.
        assert!(q.activate_next(1).is_none());
    }

    #[test]
    fn activate_next_fails_when_empty() {
        let mut q = TransferQueue::new();
        assert!(q.activate_next(1).is_none());
    }

    #[test]
    fn success_marks_done_and_advances() {
        let mut q = queue_with_two();
        let id = q.activate_next(1).unwrap();
        assert_eq!(q.report(id, Ok(())), TransferState::Done);
        // The slot is free; activating dispatches the next item.
        assert_eq!(q.activate_next(1), Some(1));
        assert_eq!(q.active().map(|i| i.id), Some(1));
    }

    #[test]
    fn activation_is_scoped_per_session() {
        let mut q = TransferQueue::new();
        q.enqueue(
            1,
            "dl".into(),
            TransferDirection::Download,
            "r".into(),
            "l".into(),
        );
        q.enqueue(
            2,
            "dl2".into(),
            TransferDirection::Download,
            "r2".into(),
            "l2".into(),
        );
        // Session 1 activates its item; session 2 can activate independently.
        assert_eq!(q.activate_next(1), Some(0));
        assert_eq!(q.activate_next(2), Some(1));
        assert_eq!(
            q.items()
                .iter()
                .filter(|i| i.state == TransferState::Active)
                .count(),
            2
        );
    }

    #[test]
    fn failure_retries_until_budget_exhausted() {
        let mut q = TransferQueue::new();
        q.enqueue(
            1,
            "dl".into(),
            TransferDirection::Download,
            "r".into(),
            "l".into(),
        );
        let id = q.activate_next(1).unwrap();
        // report() returns the outcome state; a failed item with retries left stays
        // pending (Failed) until activate_next re-dispatches it.
        assert_eq!(
            q.report(id, Err("network blip".into())),
            TransferState::Failed
        );
        assert_eq!(q.items()[0].attempt, 1);
        assert_eq!(q.items()[0].state, TransferState::Failed);
        assert_eq!(q.activate_next(1), Some(id));
        assert_eq!(q.report(id, Err("again".into())), TransferState::Failed);
        assert_eq!(q.items()[0].attempt, 2);
        assert_eq!(q.activate_next(1), Some(id));
        // Third attempt exhausts the default budget of 3 → cancelled with error kept.
        assert_eq!(q.report(id, Err("final".into())), TransferState::Cancelled);
        assert_eq!(q.items()[0].last_error.as_deref(), Some("final"));
    }

    #[test]
    fn cancel_removes_queued_but_keeps_active_as_cancelled() {
        let mut q = queue_with_two();
        // Cancel the queued (non-active) item: it disappears.
        assert!(q.cancel(1));
        assert_eq!(q.items().len(), 1);
        // Activate and cancel the active one: it stays as history.
        let id = q.activate_next(1).unwrap();
        assert!(q.cancel(id));
        assert_eq!(q.items()[0].state, TransferState::Cancelled);
        // Cancelling a finished item reports false.
        assert!(!q.cancel(id));
    }

    /// A cancelled active item still owes its completion (#35): `clear_finished` must
    /// retain it until the late report arrives, and only then may it be dropped — while
    /// the session's queue keeps moving to the next item.
    #[test]
    fn clear_finished_keeps_in_flight_cancelled_until_report() {
        let mut q = queue_with_two();
        let a = q.activate_next(1).unwrap();
        // User cancels A while it is active: state becomes Cancelled, but the manager
        // still owes its completion — the item stays in flight.
        assert!(q.cancel(a));
        q.clear_finished();
        // A survives; B is untouched and not in flight.
        assert_eq!(q.items().len(), 2);
        let item_a = q.items().iter().find(|i| i.id == a).expect("A retained");
        assert_eq!(item_a.state, TransferState::Cancelled);
        assert!(item_a.in_flight);

        // The late completion arrives: the in-flight marker clears, state stays Cancelled.
        assert_eq!(q.report(a, Ok(())), TransferState::Cancelled);
        let item_a = q.items().iter().find(|i| i.id == a).expect("A still here");
        assert!(!item_a.in_flight);

        // Now A is droppable and the session slot is free for B.
        q.clear_finished();
        assert_eq!(q.items().len(), 1);
        assert_eq!(q.items()[0].id, 1);
        assert_eq!(q.activate_next(1), Some(1));
        assert!(q.items()[0].in_flight);
    }

    #[test]
    fn report_unknown_id_is_no_error() {
        let mut q = queue_with_two();
        // Reporting an id that is not active must not panic and yields Cancelled.
        assert_eq!(q.report(99, Ok(())), TransferState::Cancelled);
    }

    #[test]
    fn clear_finished_drops_history() {
        let mut q = queue_with_two();
        let id = q.activate_next(1).unwrap();
        q.report(id, Ok(()));
        assert_eq!(q.items().len(), 2);
        q.clear_finished();
        assert_eq!(q.items().len(), 1);
        assert_eq!(q.items()[0].id, 1);
    }

    #[test]
    fn idle_when_nothing_pending() {
        let mut q = TransferQueue::new();
        assert!(q.is_idle());
        q.enqueue(
            1,
            "dl".into(),
            TransferDirection::Download,
            "r".into(),
            "l".into(),
        );
        assert!(!q.is_idle());
        let id = q.activate_next(1).unwrap();
        assert!(!q.is_idle()); // active counts as busy
        q.report(id, Ok(()));
        assert!(q.is_idle()); // done items don't keep it busy
    }

    #[test]
    fn pending_count_tracks_retries() {
        let mut q = queue_with_two();
        assert_eq!(q.pending_count(), 2);
        let id = q.activate_next(1).unwrap();
        assert_eq!(q.pending_count(), 1);
        // A failed item with retries left stays in the pending pool: back to 2.
        q.report(id, Err("x".into()));
        assert_eq!(q.pending_count(), 2);
    }

    #[test]
    fn retry_resets_budget_for_cancelled_item() {
        let mut q = TransferQueue::new();
        q.enqueue(
            1,
            "dl".into(),
            TransferDirection::Download,
            "r".into(),
            "l".into(),
        );
        let id = q.activate_next(1).unwrap();
        // Exhaust the budget: fail, re-dispatch, fail, re-dispatch, fail → cancelled.
        assert_eq!(q.report(id, Err("1".into())), TransferState::Failed);
        assert_eq!(q.activate_next(1), Some(id));
        assert_eq!(q.report(id, Err("2".into())), TransferState::Failed);
        assert_eq!(q.activate_next(1), Some(id));
        assert_eq!(q.report(id, Err("3".into())), TransferState::Cancelled);
        assert_eq!(q.items()[0].attempt, 3);
        // Manual retry puts it back as queued with a fresh budget.
        assert!(q.retry(id));
        let item = &q.items()[0];
        assert_eq!(item.state, TransferState::Queued);
        assert_eq!(item.attempt, 0);
        assert!(item.last_error.is_none());
    }

    #[test]
    fn retry_rejects_unknown_and_non_cancelled() {
        let mut q = queue_with_two();
        assert!(!q.retry(99));
        assert!(!q.retry(0)); // queued, not cancelled
    }

    #[test]
    fn items_for_session_filters_by_owner() {
        let mut q = TransferQueue::new();
        q.enqueue(
            1,
            "a".into(),
            TransferDirection::Download,
            "r".into(),
            "l".into(),
        );
        q.enqueue(
            2,
            "b".into(),
            TransferDirection::Upload,
            "r".into(),
            "l".into(),
        );
        let for_two = q.items_for_session(2);
        assert_eq!(for_two.len(), 1);
        assert_eq!(for_two[0].id, 1);
    }
}
