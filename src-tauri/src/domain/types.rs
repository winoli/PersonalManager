//! Shared domain enums and pure policy helpers (no I/O, no runtime deps).
//!
//! Consumed by the application/service layers in later tasks, so the public
//! API is intentionally larger than current usage.

use super::request_state::SkipReason;
use serde::{Deserialize, Serialize};

/// Execution lifecycle state (doc/01 §8.2). There is deliberately no
/// `skipped` variant: a skip only ever produces a `skipped` *request*
/// with no Execution or Attempt (doc/03 §28.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum OverlapPolicy {
    Skip,
    QueueOne,
    Parallel,
}

/// What a fresh trigger should do under an [`OverlapPolicy`].
///
/// * [`Run`](Self::Run) — create a new Execution.
/// * [`RecordSkipped`](Self::RecordSkipped) — record a `skipped` request
///   with the given [`SkipReason`]; no Execution, no Attempt, never a
///   failure (doc/03 §28.1).
/// * [`Enqueue`](Self::Enqueue) — take the single queue slot; `replaces`
///   marks that an older queued request is being replaced in the same
///   transaction (doc/01 §6.2 单槽排队).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum TriggerAction {
    /// Nothing holds the trigger back — start a new execution.
    Run,
    /// Record an admission-time skip (overlap or parallel limit).
    RecordSkipped { reason: SkipReason },
    /// Enqueue into the single queue slot; `replaces = true` when an older
    /// queued request loses the slot to this one.
    Enqueue { replaces: bool },
}

/// Pure trigger resolution: given the policy, how many executions are
/// active (including `waiting_retry`, doc/01 §6.2), whether a queued
/// request already holds the single slot, and the task's parallel cap,
/// decide what a new trigger does. Pure — no I/O, no clock, no randomness.
///
/// * `Skip` — anything active → overlap skip; idle → run.
/// * `QueueOne` — runs only when idle **and** nothing is queued; otherwise
///   the new request enqueues into the single slot (`replaces` tells the
///   caller to retire the previous holder as `replaced`).
/// * `Parallel` — runs while `active_count < max_parallel_executions`,
///   otherwise a `parallel_limit` skip. The cap is validated to `1..=16`
///   (default 4); `0` is out of range and fails closed (no run).
pub fn resolve_trigger(
    policy: OverlapPolicy,
    active_count: usize,
    has_queued: bool,
    max_parallel_executions: u32,
) -> TriggerAction {
    match policy {
        OverlapPolicy::Parallel => {
            let capacity = usize::try_from(max_parallel_executions).unwrap_or(0);
            if capacity > 0 && active_count < capacity {
                TriggerAction::Run
            } else {
                TriggerAction::RecordSkipped {
                    reason: SkipReason::ParallelLimit,
                }
            }
        }
        OverlapPolicy::QueueOne => {
            if active_count == 0 && !has_queued {
                TriggerAction::Run
            } else {
                TriggerAction::Enqueue { replaces: has_queued }
            }
        }
        OverlapPolicy::Skip => {
            if active_count > 0 {
                TriggerAction::RecordSkipped {
                    reason: SkipReason::Overlap,
                }
            } else {
                TriggerAction::Run
            }
        }
    }
}

/// Why an attempt/execution ended badly (or was aborted).
///
/// Retired: `missed_schedule` and `overlap_skipped` — a missed schedule or
/// an overlap/parallel-limit skip never creates an Execution (doc/03
/// §28.1), so they are request outcomes, not execution failure reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    NonZeroExit,
    SpawnFailed,
    TimedOut,
    UserCancelled,
    ClientInterrupted,
}

/// Outcome of [`TaskRetryPolicy::decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum RetryDecision {
    /// Schedule another attempt after `delay_secs`.
    Schedule { delay_secs: u64 },
    /// Give up: finalize the execution in `state`.
    Finalize { state: ExecutionState },
}

/// Default parallel cap for overlap policy `parallel`
/// (doc/01 §6.2: `maxParallelExecutions` 1..=16, 默认 4).
pub const DEFAULT_MAX_PARALLEL_EXECUTIONS: u32 = 4;

fn default_max_parallel_executions() -> u32 {
    DEFAULT_MAX_PARALLEL_EXECUTIONS
}

/// Task retry/timeout policy (doc/01 §6.2, config-export `taskPolicy`).
/// Serialized camelCase to match the spec strings (`timeoutSeconds`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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
    /// 1..=16 concurrent executions for overlap policy `parallel`
    /// (default 4). Legacy `taskPolicy` JSON without the field keeps the
    /// default.
    #[serde(default = "default_max_parallel_executions")]
    pub max_parallel_executions: u32,
}

impl TaskRetryPolicy {
    /// Decide the next step after a failed attempt.
    ///
    /// `attempt_count` is the number of attempts that have failed so far —
    /// the attempt that just failed is attempt `attempt_count`. A retry is
    /// scheduled while `attempt_count <= max_retries`.
    ///
    /// Only non-zero exit, spawn failure and timeout are retryable.
    /// User cancel and client interrupt always finalize (doc/01 §6.2:
    /// they must never trigger a retry). Missed schedules and overlap
    /// skips are not failure reasons at all — they never produce an
    /// Execution (doc/03 §28.1).
    pub fn decide(&self, attempt_count: u32, reason: FailureReason) -> RetryDecision {
        match reason {
            FailureReason::UserCancelled => RetryDecision::Finalize {
                state: ExecutionState::Cancelled,
            },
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
        if !(1..=16).contains(&self.max_parallel_executions) {
            return Err(format!(
                "max_parallel_executions must be within 1..=16, got {}",
                self.max_parallel_executions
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
        // terminal set — no `Skipped`: a skip never creates an Execution
        // (doc/03 §28.1), so it is a request status only (doc/01 §8.2)
        assert!(ExecutionState::Succeeded.is_terminal());
        assert!(ExecutionState::Failed.is_terminal());
        assert!(ExecutionState::TimedOut.is_terminal());
        assert!(ExecutionState::Cancelled.is_terminal());
        assert!(ExecutionState::Interrupted.is_terminal());
        // active set — `WaitingRetry` occupies concurrency (doc/01 §6.2)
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
            ExecutionState::Interrupted,
        ];
        assert_eq!(all.len(), 9, "doc/01 §8.2 lists nine execution states");
        for s in all {
            assert_eq!(s.is_terminal(), !s.is_active(), "{s:?} must be terminal xor active");
        }
        // the retired skip state is gone from the enum entirely
        assert!(
            serde_json::from_str::<ExecutionState>("\"skipped\"").is_err(),
            "ExecutionState must not deserialize \"skipped\""
        );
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
        // the retired `skipped` value is rejected on the way back in
        assert!(serde_json::from_str::<ExecutionState>("\"skipped\"").is_err());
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
            max_parallel_executions: 6,
        };
        let json = serde_json::to_value(p).unwrap();
        assert_eq!(json["timeoutSeconds"].as_u64(), Some(60));
        assert_eq!(json["maxRetries"].as_u64(), Some(3));
        assert_eq!(json["retryIntervalSeconds"].as_u64(), Some(30));
        assert_eq!(json["stopGraceSeconds"].as_u64(), Some(15));
        assert_eq!(json["maxParallelExecutions"].as_u64(), Some(6));
        let back: TaskRetryPolicy = serde_json::from_value(json).unwrap();
        assert_eq!(back, p);
        // null timeout round-trips
        let no_timeout = TaskRetryPolicy {
            timeout_seconds: None,
            ..p
        };
        let json = serde_json::to_value(no_timeout).unwrap();
        assert!(json["timeoutSeconds"].is_null());
        let back: TaskRetryPolicy = serde_json::from_value(json).unwrap();
        assert_eq!(back, no_timeout);
        // legacy taskPolicy JSON without the field keeps the default cap of 4
        let mut legacy = serde_json::to_value(p).unwrap();
        legacy.as_object_mut().unwrap().remove("maxParallelExecutions");
        let back: TaskRetryPolicy = serde_json::from_value(legacy).unwrap();
        assert_eq!(back.max_parallel_executions, 4);
    }

    // -- resolve_trigger truth table ----------------------------------------

    #[test]
    fn resolve_trigger_truth_table() {
        use OverlapPolicy::*;
        use TriggerAction::*;
        // (policy, active_count, has_queued, max_parallel_executions, expected)
        let cases = [
            // Parallel → Run while under the cap …
            (Parallel, 0usize, false, 4u32, Run),
            (Parallel, 3, false, 4, Run),
            (Parallel, 0, true, 4, Run),
            (Parallel, 15, false, 16, Run),
            // … at/over the cap the new trigger is skipped (recorded as a
            // request, never as an Execution; doc/01 §6.2 并发受限跳过)
            (Parallel, 4, false, 4, RecordSkipped { reason: SkipReason::ParallelLimit }),
            (Parallel, 5, true, 4, RecordSkipped { reason: SkipReason::ParallelLimit }),
            (Parallel, 16, false, 16, RecordSkipped { reason: SkipReason::ParallelLimit }),
            // cap 0 is out of the validated 1..=16 range → fail closed
            (Parallel, 0, false, 0, RecordSkipped { reason: SkipReason::ParallelLimit }),
            // QueueOne → single slot: runs only when idle and nothing queued;
            // otherwise the new request takes the slot (replacing the old)
            (QueueOne, 0, false, 4, Run),
            (QueueOne, 1, false, 4, Enqueue { replaces: false }),
            (QueueOne, 2, false, 4, Enqueue { replaces: false }),
            (QueueOne, 1, true, 4, Enqueue { replaces: true }),
            (QueueOne, 0, true, 4, Enqueue { replaces: true }),
            // Skip → overlap skip if anything is active (queued irrelevant)
            (Skip, 1, false, 4, RecordSkipped { reason: SkipReason::Overlap }),
            (Skip, 1, true, 4, RecordSkipped { reason: SkipReason::Overlap }),
            (Skip, 3, false, 4, RecordSkipped { reason: SkipReason::Overlap }),
            (Skip, 3, true, 4, RecordSkipped { reason: SkipReason::Overlap }),
            // Skip → Run if idle
            (Skip, 0, false, 4, Run),
            (Skip, 0, true, 4, Run),
        ];
        for (policy, active_count, has_queued, max_parallel, expected) in cases {
            assert_eq!(
                resolve_trigger(policy, active_count, has_queued, max_parallel),
                expected,
                "policy={policy:?} active_count={active_count} has_queued={has_queued} max={max_parallel}"
            );
        }
    }

    #[test]
    fn max_parallel_executions_defaults_to_four_and_stays_in_1_to_16() {
        // doc/01 §6.2: maxParallelExecutions 1..=16, default 4
        assert_eq!(DEFAULT_MAX_PARALLEL_EXECUTIONS, 4);
        let base = TaskRetryPolicy {
            timeout_seconds: Some(60),
            max_retries: 0,
            retry_interval_seconds: 30,
            stop_grace_seconds: 10,
            max_parallel_executions: DEFAULT_MAX_PARALLEL_EXECUTIONS,
        };
        assert!(base.validate().is_ok());
        for ok in [1u32, 4, 16] {
            assert!(
                TaskRetryPolicy {
                    max_parallel_executions: ok,
                    ..base
                }
                .validate()
                .is_ok(),
                "{ok} must be accepted"
            );
        }
        for bad in [0u32, 17] {
            assert!(
                TaskRetryPolicy {
                    max_parallel_executions: bad,
                    ..base
                }
                .validate()
                .is_err(),
                "{bad} must be rejected"
            );
        }
        // resolve_trigger honours the same range (cap 1 runs the first
        // concurrent execution, then skips)
        assert_eq!(
            resolve_trigger(OverlapPolicy::Parallel, 0, false, 1),
            TriggerAction::Run
        );
        assert_eq!(
            resolve_trigger(OverlapPolicy::Parallel, 1, false, 1),
            TriggerAction::RecordSkipped {
                reason: SkipReason::ParallelLimit
            }
        );
    }

    // -- retry policy matrix -------------------------------------------------

    fn policy(max_retries: u32) -> TaskRetryPolicy {
        TaskRetryPolicy {
            timeout_seconds: Some(60),
            max_retries,
            retry_interval_seconds: 30,
            stop_grace_seconds: 10,
            max_parallel_executions: 4,
        }
    }

    #[test]
    fn retry_policy_never_retries_non_retryable_reasons() {
        use ExecutionState as E;
        use FailureReason as R;
        let p = policy(10);
        // (reason, expected finalize state) — never retried regardless of budget.
        // Retired reasons (missed_schedule, overlap_skipped) no longer exist:
        // a skip is a request status, never an execution failure (doc/03 §28.1).
        let cases = [
            (R::UserCancelled, E::Cancelled),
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
            max_parallel_executions: 4,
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

        // max_parallel_executions: 1..=16 accepted; 0 / 17 rejected
        assert!(TaskRetryPolicy {
            max_parallel_executions: 1,
            ..base
        }
        .validate()
        .is_ok());
        assert!(TaskRetryPolicy {
            max_parallel_executions: 16,
            ..base
        }
        .validate()
        .is_ok());
        assert!(TaskRetryPolicy {
            max_parallel_executions: 0,
            ..base
        }
        .validate()
        .is_err());
        assert!(TaskRetryPolicy {
            max_parallel_executions: 17,
            ..base
        }
        .validate()
        .is_err());
    }
}
