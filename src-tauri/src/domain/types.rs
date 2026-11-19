//! Shared domain enums and pure policy helpers (no I/O, no runtime deps).
//!
//! Consumed by the application/service layers in later tasks, so the public
//! API is intentionally larger than current usage.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};

/// Execution lifecycle state (doc/01 §8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    Starting,
    Running,
    WaitingRetry,
    Stopping,
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
    Skipped,
    Interrupted,
}

impl ExecutionState {
    /// Terminal states never transition again.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded
                | Self::Failed
                | Self::TimedOut
                | Self::Cancelled
                | Self::Skipped
                | Self::Interrupted
        )
    }

    /// Active states count toward overlap decisions.
    /// `WaitingRetry` is still an active execution (doc/01 §6.2).
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Running | Self::WaitingRetry | Self::Stopping
        )
    }
}

/// Attempt lifecycle state (doc/01 §8.3). Attempts never wait for retry —
/// retries spawn fresh attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    Created,
    Starting,
    Running,
    Stopping,
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
    Interrupted,
}

impl AttemptState {
    /// Terminal states never transition again.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::TimedOut | Self::Cancelled | Self::Interrupted
        )
    }

    /// Active = not terminal.
    pub fn is_active(&self) -> bool {
        !self.is_terminal()
    }
}

/// Task overlap policy (doc/01 §6.1). Serialized as `"skip"`,
/// `"queue_one"`, `"parallel"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlapPolicy {
    Skip,
    QueueOne,
    Parallel,
}

/// What a fresh trigger should do under an [`OverlapPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerAction {
    /// Nothing holds the trigger back — start a new execution.
    Run,
    /// An execution is active — record an overlap skip (not a failure).
    RecordSkipped,
    /// An execution is active and no marker exists yet — queue one run.
    SetQueueMarker,
    /// A queue marker already exists — nothing more to queue.
    AlreadyQueued,
}

/// Pure overlap resolution: given the policy, how many executions are
/// active, and whether a queue-one marker already exists, decide what a
/// new trigger does. Pure — no I/O, no clock, no randomness.
pub fn resolve_trigger(
    policy: OverlapPolicy,
    active_count: usize,
    has_queued: bool,
) -> TriggerAction {
    match policy {
        OverlapPolicy::Parallel => TriggerAction::Run,
        OverlapPolicy::QueueOne => {
            if has_queued {
                TriggerAction::AlreadyQueued
            } else if active_count > 0 {
                TriggerAction::SetQueueMarker
            } else {
                TriggerAction::Run
            }
        }
        OverlapPolicy::Skip => {
            if active_count > 0 {
                TriggerAction::RecordSkipped
            } else {
                TriggerAction::Run
            }
        }
    }
}

/// Why an attempt/execution ended badly (or was aborted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    NonZeroExit,
    SpawnFailed,
    TimedOut,
    UserCancelled,
    MissedSchedule,
    OverlapSkipped,
    ClientInterrupted,
}

/// Outcome of [`TaskRetryPolicy::decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryDecision {
    /// Schedule another attempt after `delay_secs`.
    Schedule { delay_secs: u64 },
    /// Give up: finalize the execution in `state`.
    Finalize { state: ExecutionState },
}

/// Task retry/timeout policy (doc/01 §6.2, config-export `taskPolicy`).
/// Serialized camelCase to match the spec strings (`timeoutSeconds`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRetryPolicy {
    /// `None` = no timeout; otherwise 1..=604800 seconds.
    pub timeout_seconds: Option<u64>,
    /// 0..=10. `0` means the first failure finalizes immediately.
    pub max_retries: u32,
    /// 1..=86400 seconds between retries.
    pub retry_interval_seconds: u64,
    /// 1..=300 seconds granted for a graceful stop.
    pub stop_grace_seconds: u64,
}

impl TaskRetryPolicy {
    /// Decide the next step after a failed attempt.
    ///
    /// `attempt_count` is the number of attempts that have failed so far —
    /// the attempt that just failed is attempt `attempt_count`. A retry is
    /// scheduled while `attempt_count <= max_retries`.
    ///
    /// Only non-zero exit, spawn failure and timeout are retryable.
    /// User cancel, missed schedule, overlap skip and client interrupt
    /// always finalize (doc/01 §6.2: they must never trigger a retry).
    pub fn decide(&self, attempt_count: u32, reason: FailureReason) -> RetryDecision {
        match reason {
            FailureReason::UserCancelled => RetryDecision::Finalize {
                state: ExecutionState::Cancelled,
            },
            // A missed schedule and an overlap skip both mean "never ran":
            // finalize as skipped, not as a failure (doc/01 §6.1 "错过计划
            // 一律跳过", "重叠跳过…不标记为执行失败").
            FailureReason::MissedSchedule | FailureReason::OverlapSkipped => {
                RetryDecision::Finalize {
                    state: ExecutionState::Skipped,
                }
            }
            FailureReason::ClientInterrupted => RetryDecision::Finalize {
                state: ExecutionState::Interrupted,
            },
            FailureReason::NonZeroExit | FailureReason::SpawnFailed | FailureReason::TimedOut => {
                if attempt_count <= self.max_retries {
                    RetryDecision::Schedule {
                        delay_secs: self.retry_interval_seconds,
                    }
                } else {
                    let state = match reason {
                        FailureReason::TimedOut => ExecutionState::TimedOut,
                        _ => ExecutionState::Failed,
                    };
                    RetryDecision::Finalize { state }
                }
            }
        }
    }

    /// Field-range validation (doc/01 §6.2 / config-export `taskPolicy`).
    /// Application-layer validation may add cross-field checks later.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(timeout) = self.timeout_seconds {
            if !(1..=604800).contains(&timeout) {
                return Err(format!(
                    "timeout_seconds must be None or within 1..=604800, got {timeout}"
                ));
            }
        }
        if self.max_retries > 10 {
            return Err(format!(
                "max_retries must be within 0..=10, got {}",
                self.max_retries
            ));
        }
        if !(1..=86400).contains(&self.retry_interval_seconds) {
            return Err(format!(
                "retry_interval_seconds must be within 1..=86400, got {}",
                self.retry_interval_seconds
            ));
        }
        if !(1..=300).contains(&self.stop_grace_seconds) {
            return Err(format!(
                "stop_grace_seconds must be within 1..=300, got {}",
                self.stop_grace_seconds
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- ExecutionState ------------------------------------------------------

    #[test]
    fn execution_state_terminal_and_active_partition() {
        // terminal set
        assert!(ExecutionState::Succeeded.is_terminal());
        assert!(ExecutionState::Failed.is_terminal());
        assert!(ExecutionState::TimedOut.is_terminal());
        assert!(ExecutionState::Cancelled.is_terminal());
        assert!(ExecutionState::Skipped.is_terminal());
        assert!(ExecutionState::Interrupted.is_terminal());
        // active set
        assert!(ExecutionState::Starting.is_active());
        assert!(ExecutionState::Running.is_active());
        assert!(ExecutionState::WaitingRetry.is_active());
        assert!(ExecutionState::Stopping.is_active());
        // partition: every variant is exactly one of terminal/active
        let all = [
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::WaitingRetry,
            ExecutionState::Stopping,
            ExecutionState::Succeeded,
            ExecutionState::Failed,
            ExecutionState::TimedOut,
            ExecutionState::Cancelled,
            ExecutionState::Skipped,
            ExecutionState::Interrupted,
        ];
        for s in all {
            assert_eq!(s.is_terminal(), !s.is_active(), "{s:?} must be terminal xor active");
        }
    }

    // -- AttemptState --------------------------------------------------------

    #[test]
    fn attempt_state_terminal_classification() {
        assert!(AttemptState::Succeeded.is_terminal());
        assert!(AttemptState::Failed.is_terminal());
        assert!(AttemptState::TimedOut.is_terminal());
        assert!(AttemptState::Cancelled.is_terminal());
        assert!(AttemptState::Interrupted.is_terminal());
        assert!(!AttemptState::Created.is_terminal());
        assert!(!AttemptState::Starting.is_terminal());
        assert!(!AttemptState::Running.is_terminal());
        assert!(!AttemptState::Stopping.is_terminal());
        // active = complement of terminal
        assert!(AttemptState::Created.is_active());
        assert!(AttemptState::Starting.is_active());
        assert!(AttemptState::Running.is_active());
        assert!(AttemptState::Stopping.is_active());
        assert!(!AttemptState::Succeeded.is_active());
        assert!(!AttemptState::Failed.is_active());
        assert!(!AttemptState::TimedOut.is_active());
        assert!(!AttemptState::Cancelled.is_active());
        assert!(!AttemptState::Interrupted.is_active());
    }

    // -- serde (spec strings) ------------------------------------------------

    #[test]
    fn execution_state_serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&ExecutionState::Starting).unwrap(),
            "\"starting\""
        );
        assert_eq!(
            serde_json::to_string(&ExecutionState::WaitingRetry).unwrap(),
            "\"waiting_retry\""
        );
        assert_eq!(
            serde_json::to_string(&ExecutionState::TimedOut).unwrap(),
            "\"timed_out\""
        );
        assert_eq!(
            serde_json::to_string(&ExecutionState::Interrupted).unwrap(),
            "\"interrupted\""
        );
        let back: ExecutionState = serde_json::from_str("\"skipped\"").unwrap();
        assert_eq!(back, ExecutionState::Skipped);
    }

    #[test]
    fn attempt_state_serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&AttemptState::Created).unwrap(),
            "\"created\""
        );
        assert_eq!(
            serde_json::to_string(&AttemptState::Stopping).unwrap(),
            "\"stopping\""
        );
        let back: AttemptState = serde_json::from_str("\"timed_out\"").unwrap();
        assert_eq!(back, AttemptState::TimedOut);
    }

    #[test]
    fn overlap_policy_serializes_as_spec_strings() {
        assert_eq!(serde_json::to_string(&OverlapPolicy::Skip).unwrap(), "\"skip\"");
        assert_eq!(
            serde_json::to_string(&OverlapPolicy::QueueOne).unwrap(),
            "\"queue_one\""
        );
        assert_eq!(
            serde_json::to_string(&OverlapPolicy::Parallel).unwrap(),
            "\"parallel\""
        );
        let back: OverlapPolicy = serde_json::from_str("\"queue_one\"").unwrap();
        assert_eq!(back, OverlapPolicy::QueueOne);
    }

    #[test]
    fn task_retry_policy_serializes_camel_case() {
        let p = TaskRetryPolicy {
            timeout_seconds: Some(60),
            max_retries: 3,
            retry_interval_seconds: 30,
            stop_grace_seconds: 15,
        };
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["timeoutSeconds"].as_u64(), Some(60));
        assert_eq!(json["maxRetries"].as_u64(), Some(3));
        assert_eq!(json["retryIntervalSeconds"].as_u64(), Some(30));
        assert_eq!(json["stopGraceSeconds"].as_u64(), Some(15));
        let back: TaskRetryPolicy = serde_json::from_value(json).unwrap();
        assert_eq!(back, p);
        // null timeout round-trips
        let no_timeout = TaskRetryPolicy {
            timeout_seconds: None,
            ..p
        };
        let json = serde_json::to_value(&no_timeout).unwrap();
        assert!(json["timeoutSeconds"].is_null());
        let back: TaskRetryPolicy = serde_json::from_value(json).unwrap();
        assert_eq!(back, no_timeout);
    }

    // -- resolve_trigger truth table ----------------------------------------

    #[test]
    fn resolve_trigger_truth_table() {
        use OverlapPolicy::*;
        use TriggerAction::*;
        // (policy, active_count, has_queued, expected)
        let cases = [
            // Parallel → Run always
            (Parallel, 0usize, false, Run),
            (Parallel, 1, false, Run),
            (Parallel, 1, true, Run),
            (Parallel, 5, true, Run),
            // QueueOne → AlreadyQueued if queued marker exists
            (QueueOne, 0, true, AlreadyQueued),
            (QueueOne, 1, true, AlreadyQueued),
            (QueueOne, 2, true, AlreadyQueued),
            // QueueOne → SetQueueMarker if active but nothing queued yet
            (QueueOne, 1, false, SetQueueMarker),
            (QueueOne, 2, false, SetQueueMarker),
            // QueueOne → Run if idle
            (QueueOne, 0, false, Run),
            // Skip → RecordSkipped if anything active (queued flag irrelevant)
            (Skip, 1, false, RecordSkipped),
            (Skip, 1, true, RecordSkipped),
            (Skip, 3, false, RecordSkipped),
            (Skip, 3, true, RecordSkipped),
            // Skip → Run if idle
            (Skip, 0, false, Run),
            (Skip, 0, true, Run),
        ];
        for (policy, active_count, has_queued, expected) in cases {
            assert_eq!(
                resolve_trigger(policy, active_count, has_queued),
                expected,
                "policy={policy:?} active_count={active_count} has_queued={has_queued}"
            );
        }
    }

    // -- retry policy matrix -------------------------------------------------

    fn policy(max_retries: u32) -> TaskRetryPolicy {
        TaskRetryPolicy {
            timeout_seconds: Some(60),
            max_retries,
            retry_interval_seconds: 30,
            stop_grace_seconds: 10,
        }
    }

    #[test]
    fn retry_policy_never_retries_non_retryable_reasons() {
        use ExecutionState as E;
        use FailureReason as R;
        let p = policy(10);
        // (reason, expected finalize state) — never retried regardless of budget
        let cases = [
            (R::UserCancelled, E::Cancelled),
            (R::MissedSchedule, E::Skipped),
            (R::OverlapSkipped, E::Skipped),
            (R::ClientInterrupted, E::Interrupted),
        ];
        for (reason, expected) in cases {
            for attempt_count in [1u32, 2, 11] {
                assert_eq!(
                    p.decide(attempt_count, reason),
                    RetryDecision::Finalize { state: expected },
                    "reason={reason:?} attempt_count={attempt_count}"
                );
            }
        }
    }

    #[test]
    fn retry_policy_schedules_while_within_budget() {
        use FailureReason as R;
        let p = policy(2);
        for reason in [R::NonZeroExit, R::SpawnFailed, R::TimedOut] {
            for attempt_count in [1u32, 2] {
                assert_eq!(
                    p.decide(attempt_count, reason),
                    RetryDecision::Schedule { delay_secs: 30 },
                    "reason={reason:?} attempt_count={attempt_count}"
                );
            }
        }
    }

    #[test]
    fn retry_policy_finalizes_when_budget_exhausted() {
        use ExecutionState as E;
        use FailureReason as R;
        let p = policy(2);
        // attempt_count 3 > max_retries 2 → finalize with per-reason state
        assert_eq!(
            p.decide(3, R::NonZeroExit),
            RetryDecision::Finalize { state: E::Failed }
        );
        assert_eq!(
            p.decide(3, R::SpawnFailed),
            RetryDecision::Finalize { state: E::Failed }
        );
        assert_eq!(
            p.decide(3, R::TimedOut),
            RetryDecision::Finalize { state: E::TimedOut }
        );
        // well beyond budget still finalizes
        assert_eq!(
            p.decide(99, R::NonZeroExit),
            RetryDecision::Finalize { state: E::Failed }
        );
    }

    #[test]
    fn retry_policy_zero_max_retries_finalizes_immediately() {
        use ExecutionState as E;
        use FailureReason as R;
        let p = policy(0);
        // attempt 1 just failed and budget is 0 → finalize right away
        assert_eq!(
            p.decide(1, R::NonZeroExit),
            RetryDecision::Finalize { state: E::Failed }
        );
        assert_eq!(
            p.decide(1, R::SpawnFailed),
            RetryDecision::Finalize { state: E::Failed }
        );
        assert_eq!(
            p.decide(1, R::TimedOut),
            RetryDecision::Finalize { state: E::TimedOut }
        );
    }

    // -- validate() boundaries ----------------------------------------------

    #[test]
    fn retry_policy_validate_boundaries() {
        let base = TaskRetryPolicy {
            timeout_seconds: Some(1),
            max_retries: 0,
            retry_interval_seconds: 1,
            stop_grace_seconds: 1,
        };
        assert!(base.validate().is_ok());

        // timeout_seconds: None allowed; 1..=604800 accepted; 0 / 604801 rejected
        assert!(TaskRetryPolicy {
            timeout_seconds: None,
            ..base
        }
        .validate()
        .is_ok());
        assert!(TaskRetryPolicy {
            timeout_seconds: Some(0),
            ..base
        }
        .validate()
        .is_err());
        assert!(TaskRetryPolicy {
            timeout_seconds: Some(1),
            ..base
        }
        .validate()
        .is_ok());
        assert!(TaskRetryPolicy {
            timeout_seconds: Some(604800),
            ..base
        }
        .validate()
        .is_ok());
        assert!(TaskRetryPolicy {
            timeout_seconds: Some(604801),
            ..base
        }
        .validate()
        .is_err());

        // max_retries: 0..=10 accepted; 11 rejected
        assert!(TaskRetryPolicy {
            max_retries: 10,
            ..base
        }
        .validate()
        .is_ok());
        assert!(TaskRetryPolicy {
            max_retries: 11,
            ..base
        }
        .validate()
        .is_err());

        // retry_interval_seconds: 1..=86400 accepted; 0 / 86401 rejected
        assert!(TaskRetryPolicy {
            retry_interval_seconds: 0,
            ..base
        }
        .validate()
        .is_err());
        assert!(TaskRetryPolicy {
            retry_interval_seconds: 86400,
            ..base
        }
        .validate()
        .is_ok());
        assert!(TaskRetryPolicy {
            retry_interval_seconds: 86401,
            ..base
        }
        .validate()
        .is_err());

        // stop_grace_seconds: 1..=300 accepted; 0 / 301 rejected
        assert!(TaskRetryPolicy {
            stop_grace_seconds: 300,
            ..base
        }
        .validate()
        .is_ok());
        assert!(TaskRetryPolicy {
            stop_grace_seconds: 301,
            ..base
        }
        .validate()
        .is_err());
    }
}
