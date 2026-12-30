//! Task request admission state (doc/03 §28.1–§28.2, doc/01 §8.2).
//!
//! A request keeps two things apart that must never be confused:
//!
//! * the **immutable initial receipt** [`RequestOutcome`] — what the caller
//!   was told at admission (`started | queued | skipped`); it never changes
//!   when the request later dequeues, is replaced or is cancelled
//!   (doc/03 §28.1: "`outcome` 是初始回执，不随后续状态改变"), and
//! * the **current status** [`RequestStatus`] — the five-value state that
//!   only a `queued` request may still move away from.
//!
//! Skipped and replaced requests never own an Execution or Attempt
//! (doc/03 §28.1: `skip` … 无 Execution 或 Attempt, 不计失败). Pure domain
//! code: no I/O, no clock, no randomness.


use super::task_state::TransitionError;
use serde::{Deserialize, Serialize};

/// Immutable initial receipt of a request (doc/03 §28.1): returned once at
/// admission and never rewritten — later status changes do not touch it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum RequestOutcome {
    /// Accepted and already assigned an Execution (the process itself may
    /// still be starting).
    Started,
    /// Accepted into the single `queue_one` slot.
    Queued,
    /// Rejected at admission (overlap skip or parallel limit): no Execution
    /// or Attempt is ever created for it.
    Skipped,
}

/// Current request status — the five values of doc/03 §28.1/§28.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    /// Waiting in the single queue slot.
    Queued,
    /// An Execution is (or was) assigned.
    Started,
    /// Lost the queue slot to a newer request (doc/01 §6.2 已替换).
    Replaced,
    /// Cancelled while queued (doc/03 §28.2 `cancelRequest`).
    Cancelled,
    /// Skipped at admission — terminal from the start.
    Skipped,
}

/// Why a request was skipped at admission (doc/03 §28.1). Skips never
/// create an Execution or Attempt and are never counted as a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Overlap policy `skip` fired while an execution was active.
    Overlap,
    /// Overlap policy `parallel` had reached `maxParallelExecutions`.
    ParallelLimit,
}

/// Why a queued request left the queue without running — the `reason` of
/// doc/03 §28.2 (`user | shutdown | recovery | authorization_changed |
/// package_changed | validation_failed`). Replacements use
/// [`RequestStatus::Replaced`] and carry no cancel reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    User,
    Shutdown,
    Recovery,
    AuthorizationChanged,
    PackageChanged,
    ValidationFailed,
}

impl RequestOutcome {
    /// The status a fresh request starts in: receipt and initial status are
    /// the same value.
    pub fn initial_status(self) -> RequestStatus {
        match self {
            Self::Started => RequestStatus::Started,
            Self::Queued => RequestStatus::Queued,
            Self::Skipped => RequestStatus::Skipped,
        }
    }

    /// Only an `started` receipt owns an Execution; `queued` and `skipped`
    /// receipts never generate one (doc/03 §28.1).
    pub fn creates_execution(self) -> bool {
        matches!(self, Self::Started)
    }
}

impl RequestStatus {
    /// `queued` is the only non-terminal status (doc/03 §28.1: 其他请求状态
    /// 均为终态).
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Queued)
    }

    /// Only `started` carries an `executionId`
    /// (doc/03 §28.2: **仅** `started` 带 `executionId`).
    pub fn requires_execution(&self) -> bool {
        matches!(self, Self::Started)
    }

    /// Legal status moves: `queued → started | replaced | cancelled`.
    /// Everything else is terminal; a skip can only ever be admitted, never
    /// transitioned into.
    pub fn can_transition_to(&self, to: RequestStatus) -> bool {
        matches!(
            (self, to),
            (Self::Queued, Self::Started | Self::Replaced | Self::Cancelled)
        )
    }
}

/// Consistency between the immutable receipt and the current status.
///
/// - `started` receipts stay `started` (they are terminal),
/// - `skipped` receipts stay `skipped`,
/// - `queued` receipts may move to `started | replaced | cancelled`.
///
/// The database enforces the same matrix with CHECK constraints on
/// `task_requests` (0001_initial_schema.sql).
pub fn receipt_matches_status(outcome: RequestOutcome, status: RequestStatus) -> bool {
    match outcome {
        RequestOutcome::Started => status == RequestStatus::Started,
        RequestOutcome::Skipped => status == RequestStatus::Skipped,
        RequestOutcome::Queued => matches!(
            status,
            RequestStatus::Queued
                | RequestStatus::Started
                | RequestStatus::Replaced
                | RequestStatus::Cancelled
        ),
    }
}

/// State machine for one task request: the receipt is fixed at admission,
/// only the status moves (doc/03 §28.1). Illegal transitions return
/// [`TransitionError`] and leave the state unchanged; non-terminal
/// self-transitions are idempotent no-ops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestStateMachine {
    /// Immutable initial receipt — there is deliberately no setter.
    outcome: RequestOutcome,
    status: RequestStatus,
}

impl RequestStateMachine {
    /// A freshly admitted request: status equals the receipt.
    pub fn new(outcome: RequestOutcome) -> Self {
        Self {
            outcome,
            status: outcome.initial_status(),
        }
    }

    /// Rehydrate a stored pair. `None` when receipt and status disagree —
    /// the schema CHECKs make that unreachable for persisted rows.
    pub fn from_parts(outcome: RequestOutcome, status: RequestStatus) -> Option<Self> {
        receipt_matches_status(outcome, status).then_some(Self { outcome, status })
    }

    /// The immutable initial receipt (doc/03 §28.1).
    pub fn outcome(&self) -> RequestOutcome {
        self.outcome
    }

    /// The current five-value status.
    pub fn status(&self) -> RequestStatus {
        self.status
    }

    /// Attempt a status transition; illegal transitions return
    /// [`TransitionError`] without changing the state. Terminal statuses
    /// reject everything, including their own id.
    pub fn transition(&mut self, to: RequestStatus) -> Result<(), TransitionError<RequestStatus>> {
        let from = self.status;
        if from == to {
            // idempotent no-op while still queued; terminal statuses latch
            return if from.is_terminal() {
                Err(TransitionError { from, to })
            } else {
                Ok(())
            };
        }
        if !from.can_transition_to(to) {
            return Err(TransitionError { from, to });
        }
        self.status = to;
        Ok(())
    }

    /// Whether this request owns (or will own) an Execution — `true` only
    /// for `started`; skipped, replaced, cancelled and still-queued
    /// requests never get one (doc/03 §28.1).
    pub fn requires_execution(&self) -> bool {
        self.status.requires_execution() && self.outcome.creates_execution()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Receipt a stored status was admitted with (the pair must agree).
    fn receipt_for(status: RequestStatus) -> RequestOutcome {
        match status {
            RequestStatus::Started => RequestOutcome::Started,
            RequestStatus::Skipped => RequestOutcome::Skipped,
            _ => RequestOutcome::Queued,
        }
    }

    #[test]
    fn receipt_is_immutable_and_names_the_initial_status() {
        for (outcome, initial) in [
            (RequestOutcome::Started, RequestStatus::Started),
            (RequestOutcome::Queued, RequestStatus::Queued),
            (RequestOutcome::Skipped, RequestStatus::Skipped),
        ] {
            let mut m = RequestStateMachine::new(outcome);
            assert_eq!(m.outcome(), outcome);
            assert_eq!(m.status(), initial, "{outcome:?} starts as {initial:?}");
            // a queued request dequeues later — the receipt must not follow
            if outcome == RequestOutcome::Queued {
                assert!(m.transition(RequestStatus::Started).is_ok());
                assert_eq!(m.status(), RequestStatus::Started);
            }
            assert_eq!(m.outcome(), outcome, "outcome is the immutable receipt");
        }
    }

    #[test]
    fn only_queued_requests_can_change_status() {
        // queued → started | replaced | cancelled are the only legal moves
        // (doc/03 §28.1); a skip happens at admission, never afterwards
        for to in [
            RequestStatus::Started,
            RequestStatus::Replaced,
            RequestStatus::Cancelled,
        ] {
            let mut m = RequestStateMachine::new(RequestOutcome::Queued);
            assert!(m.transition(to).is_ok(), "queued → {to:?}");
            assert_eq!(m.status(), to);
            assert_eq!(m.outcome(), RequestOutcome::Queued, "receipt unchanged");
        }
        let mut m = RequestStateMachine::new(RequestOutcome::Queued);
        assert!(m.transition(RequestStatus::Skipped).is_err(), "queued → skipped");
        assert_eq!(m.status(), RequestStatus::Queued, "state unchanged after rejection");
        // non-terminal self-transition stays idempotent
        let mut m = RequestStateMachine::new(RequestOutcome::Queued);
        assert!(m.transition(RequestStatus::Queued).is_ok());

        // every other status is terminal: no move at all, including its own id
        for status in [
            RequestStatus::Started,
            RequestStatus::Replaced,
            RequestStatus::Cancelled,
            RequestStatus::Skipped,
        ] {
            for to in [
                RequestStatus::Queued,
                RequestStatus::Started,
                RequestStatus::Replaced,
                RequestStatus::Cancelled,
                RequestStatus::Skipped,
            ] {
                let mut m =
                    RequestStateMachine::from_parts(receipt_for(status), status).expect("consistent");
                assert!(m.transition(to).is_err(), "{status:?} → {to:?} must be rejected");
                assert_eq!(m.status(), status, "state unchanged after rejection");
            }
        }
    }

    #[test]
    fn skipped_and_replaced_requests_never_own_an_execution() {
        // admission-time skips and queue replacements never get an Execution
        // or Attempt (doc/03 §28.1) …
        for (outcome, status) in [
            (RequestOutcome::Skipped, RequestStatus::Skipped),
            (RequestOutcome::Queued, RequestStatus::Replaced),
            (RequestOutcome::Queued, RequestStatus::Cancelled),
            (RequestOutcome::Queued, RequestStatus::Queued),
        ] {
            let m = RequestStateMachine::from_parts(outcome, status).expect("consistent");
            assert!(
                !m.requires_execution(),
                "{outcome:?}/{status:?} must not own an execution"
            );
            assert!(!outcome.creates_execution());
        }
        // … only an admitted `started` request does
        let m = RequestStateMachine::new(RequestOutcome::Started);
        assert!(m.requires_execution());
        assert!(RequestOutcome::Started.creates_execution());

        // a skipped request can never grow an execution later
        let mut m = RequestStateMachine::new(RequestOutcome::Skipped);
        assert!(m.transition(RequestStatus::Started).is_err());
        assert!(!m.requires_execution());
    }

    #[test]
    fn queue_slot_moves_to_the_new_request_and_the_old_one_becomes_replaced() {
        // the single queue slot is handed to the newer request; the previous
        // holder becomes `replaced` in the same transaction but keeps its
        // own receipt and subject history (doc/01 §6.2, doc/03 §28.1)
        let mut old = RequestStateMachine::new(RequestOutcome::Queued);
        assert_eq!(old.status(), RequestStatus::Queued);
        assert!(old.transition(RequestStatus::Replaced).is_ok());
        assert_eq!(old.status(), RequestStatus::Replaced);
        assert_eq!(
            old.outcome(),
            RequestOutcome::Queued,
            "the old subject keeps its original receipt"
        );
        assert!(!old.requires_execution(), "a replaced request never runs");

        // the new request takes the single slot
        let new = RequestStateMachine::new(RequestOutcome::Queued);
        assert_eq!(new.status(), RequestStatus::Queued);
        assert_eq!(new.outcome(), RequestOutcome::Queued);
        assert!(!new.requires_execution(), "still waiting, no execution yet");
    }

    #[test]
    fn receipt_and_status_pairs_are_consistent() {
        for outcome in [
            RequestOutcome::Started,
            RequestOutcome::Queued,
            RequestOutcome::Skipped,
        ] {
            for status in [
                RequestStatus::Queued,
                RequestStatus::Started,
                RequestStatus::Replaced,
                RequestStatus::Cancelled,
                RequestStatus::Skipped,
            ] {
                let expected = receipt_matches_status(outcome, status);
                assert_eq!(
                    RequestStateMachine::from_parts(outcome, status).is_some(),
                    expected,
                    "{outcome:?} + {status:?}"
                );
            }
        }
        // a dequeued request keeps its `queued` receipt …
        assert!(receipt_matches_status(RequestOutcome::Queued, RequestStatus::Started));
        assert!(receipt_matches_status(RequestOutcome::Queued, RequestStatus::Replaced));
        assert!(receipt_matches_status(RequestOutcome::Queued, RequestStatus::Cancelled));
        // … but a `started` receipt never un-starts and a skip is never late
        assert!(!receipt_matches_status(RequestOutcome::Started, RequestStatus::Queued));
        assert!(!receipt_matches_status(RequestOutcome::Started, RequestStatus::Replaced));
        assert!(!receipt_matches_status(RequestOutcome::Queued, RequestStatus::Skipped));
        assert!(!receipt_matches_status(RequestOutcome::Skipped, RequestStatus::Started));
    }

    #[test]
    fn request_enums_serialize_as_sql_values() {
        // the DB CHECK constraints in 0001_initial_schema.sql are asserted
        // against these same strings in infrastructure::db
        assert_eq!(serde_json::to_string(&RequestOutcome::Started).unwrap(), "\"started\"");
        assert_eq!(serde_json::to_string(&RequestOutcome::Queued).unwrap(), "\"queued\"");
        assert_eq!(serde_json::to_string(&RequestOutcome::Skipped).unwrap(), "\"skipped\"");

        assert_eq!(serde_json::to_string(&RequestStatus::Queued).unwrap(), "\"queued\"");
        assert_eq!(serde_json::to_string(&RequestStatus::Started).unwrap(), "\"started\"");
        assert_eq!(serde_json::to_string(&RequestStatus::Replaced).unwrap(), "\"replaced\"");
        assert_eq!(serde_json::to_string(&RequestStatus::Cancelled).unwrap(), "\"cancelled\"");
        assert_eq!(serde_json::to_string(&RequestStatus::Skipped).unwrap(), "\"skipped\"");

        assert_eq!(serde_json::to_string(&SkipReason::Overlap).unwrap(), "\"overlap\"");
        assert_eq!(
            serde_json::to_string(&SkipReason::ParallelLimit).unwrap(),
            "\"parallel_limit\""
        );

        assert_eq!(serde_json::to_string(&CancelReason::User).unwrap(), "\"user\"");
        assert_eq!(serde_json::to_string(&CancelReason::Shutdown).unwrap(), "\"shutdown\"");
        assert_eq!(serde_json::to_string(&CancelReason::Recovery).unwrap(), "\"recovery\"");
        assert_eq!(
            serde_json::to_string(&CancelReason::AuthorizationChanged).unwrap(),
            "\"authorization_changed\""
        );
        assert_eq!(
            serde_json::to_string(&CancelReason::PackageChanged).unwrap(),
            "\"package_changed\""
        );
        assert_eq!(
            serde_json::to_string(&CancelReason::ValidationFailed).unwrap(),
            "\"validation_failed\""
        );

        let back: RequestStatus = serde_json::from_str("\"replaced\"").unwrap();
        assert_eq!(back, RequestStatus::Replaced);
        let back: RequestOutcome = serde_json::from_str("\"queued\"").unwrap();
        assert_eq!(back, RequestOutcome::Queued);
    }
}
