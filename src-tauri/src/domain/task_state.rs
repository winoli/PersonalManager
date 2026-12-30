//! Task Execution / Attempt state machines.
//!
//! Legal transitions follow doc/01 §8.2–§8.3. All transitions must go through
//! the state machine; illegal transitions return `Err` and leave the state
//! unchanged.

use super::types::{AttemptState, ExecutionState};

/// Error returned when a transition violates the state machine.
/// The state machine is left unchanged when this is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionError<S> {
    /// State the machine was in when the transition was attempted.
    pub from: S,
    /// State the caller tried to move to.
    pub to: S,
}

impl<S: std::fmt::Debug> std::fmt::Display for TransitionError<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "illegal transition {:?} -> {:?}", self.from, self.to)
    }
}

impl<S: std::fmt::Debug> std::error::Error for TransitionError<S> {}

/// State machine for a single task Execution (doc/01 §8.2).
///
/// All execution state changes must go through this machine; illegal
/// transitions return [`TransitionError`] and leave the state unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionStateMachine {
    state: ExecutionState,
}

impl ExecutionStateMachine {
    /// New executions begin in `Starting`.
    pub fn new() -> Self {
        Self {
            state: ExecutionState::Starting,
        }
    }

    /// Build a machine around an existing state (e.g. rehydrated from the
    /// database). Terminal states are only reachable this way — there is
    /// no skip state: a skip never creates an Execution (doc/03 §28.1).
    pub fn from_state(state: ExecutionState) -> Self {
        Self { state }
    }

    /// Current state.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn state(&self) -> ExecutionState {
        self.state
    }

    /// Attempt a transition. Illegal transitions return [`TransitionError`]
    /// without changing the state. Re-applying the current *non-terminal*
    /// state is an idempotent no-op success (doc/01 §10.1); terminal states
    /// reject everything, including their own id.
    pub fn transition(
        &mut self,
        to: ExecutionState,
    ) -> Result<(), TransitionError<ExecutionState>> {
        let from = self.state;
        if from.is_terminal() {
            return Err(TransitionError { from, to });
        }
        if from == to {
            return Ok(()); // idempotent no-op on active states
        }
        if !Self::is_legal(from, to) {
            return Err(TransitionError { from, to });
        }
        self.state = to;
        Ok(())
    }

    /// Active = Starting | Running | WaitingRetry | Stopping.
    /// Delegates to [`ExecutionState::is_active`]. `WaitingRetry` counts
    /// as active — it occupies concurrency (doc/01 §6.2).
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// Whether the execution has reached a final state.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    /// Legal transitions (doc/01 §8.2). There is no `Skipped` state to
    /// enter: an overlap or parallel-limit skip is recorded on the
    /// *request* (`RequestState`), never on an Execution.
    fn is_legal(from: ExecutionState, to: ExecutionState) -> bool {
        use ExecutionState::*;
        match from {
            Starting => matches!(to, Running | Stopping | Failed | Cancelled | Interrupted),
            Running => matches!(
                to,
                WaitingRetry | Stopping | Succeeded | Failed | TimedOut | Cancelled | Interrupted
            ),
            // give-up edges (Failed/TimedOut) are legal while waiting
            WaitingRetry => matches!(
                to,
                Running | Stopping | Failed | TimedOut | Cancelled | Interrupted
            ),
            // classified by how the process ended during the grace period;
            // the normal user-stop path is Cancelled regardless of exit code
            Stopping => matches!(to, Cancelled | Succeeded | Failed | TimedOut | Interrupted),
            // terminal states allow no transitions
            _ => false,
        }
    }
}

impl Default for ExecutionStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

/// State machine for a single Attempt (doc/01 §8.3). Same pattern as
/// [`ExecutionStateMachine`], minus `WaitingRetry`: attempts
/// never wait for retry — each retry creates a fresh attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptStateMachine {
    state: AttemptState,
}

impl AttemptStateMachine {
    /// New attempts begin in `Created` (persisted before any process is
    /// spawned, doc/01 §10.1).
    pub fn new() -> Self {
        Self {
            state: AttemptState::Created,
        }
    }

    /// Build a machine around an existing state (e.g. rehydrated from the
    /// database).
    pub fn from_state(state: AttemptState) -> Self {
        Self { state }
    }

    /// Current state.
    pub fn state(&self) -> AttemptState {
        self.state
    }

    /// Attempt a transition; illegal transitions return [`TransitionError`]
    /// and leave the state unchanged. Non-terminal self-transitions are
    /// idempotent no-ops; terminal states reject everything.
    pub fn transition(&mut self, to: AttemptState) -> Result<(), TransitionError<AttemptState>> {
        let from = self.state;
        if from.is_terminal() {
            return Err(TransitionError { from, to });
        }
        if from == to {
            return Ok(()); // idempotent no-op on active states
        }
        if !Self::is_legal(from, to) {
            return Err(TransitionError { from, to });
        }
        self.state = to;
        Ok(())
    }

    /// Active = Created | Starting | Running | Stopping.
    /// Delegates to [`AttemptState::is_active`].
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// Whether the attempt has reached a final state.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    /// Legal transitions (doc/01 §8.3).
    fn is_legal(from: AttemptState, to: AttemptState) -> bool {
        use AttemptState::*;
        match from {
            // spawn failure can land before the process exists
            Created => matches!(to, Starting | Failed),
            Starting => matches!(to, Running | Stopping | Failed | Cancelled | Interrupted),
            Running => matches!(
                to,
                Stopping | Succeeded | Failed | TimedOut | Cancelled | Interrupted
            ),
            Stopping => matches!(to, Cancelled | Succeeded | Failed | TimedOut | Interrupted),
            // terminal states allow no transitions
            _ => false,
        }
    }
}

impl Default for AttemptStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn all_execution_states() -> [ExecutionState; 9] {
        [
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::WaitingRetry,
            ExecutionState::Stopping,
            ExecutionState::Succeeded,
            ExecutionState::Failed,
            ExecutionState::TimedOut,
            ExecutionState::Cancelled,
            ExecutionState::Interrupted,
        ]
    }

    // -- ExecutionStateMachine: basics ---------------------------------------

    #[test]
    fn execution_new_starts_at_starting() {
        let m = ExecutionStateMachine::new();
        assert_eq!(m.state(), ExecutionState::Starting);
        assert!(m.is_active());
        assert!(!m.is_terminal());
    }

    // -- ExecutionStateMachine: legal transitions ----------------------------

    #[test]
    fn execution_starting_transitions_are_legal() {
        for to in [
            ExecutionState::Running,
            ExecutionState::Stopping,
            ExecutionState::Failed, // spawn failed
            ExecutionState::Cancelled,
            ExecutionState::Interrupted,
        ] {
            let mut m = ExecutionStateMachine::new();
            assert!(m.transition(to).is_ok(), "Starting → {to:?}");
            assert_eq!(m.state(), to);
        }
    }

    #[test]
    fn execution_running_transitions_are_legal() {
        for to in [
            ExecutionState::WaitingRetry,
            ExecutionState::Stopping,
            ExecutionState::Succeeded,
            ExecutionState::Failed,
            ExecutionState::TimedOut,
            ExecutionState::Cancelled,
            ExecutionState::Interrupted,
        ] {
            let mut m = ExecutionStateMachine::new();
            assert!(m.transition(ExecutionState::Running).is_ok());
            assert!(m.transition(to).is_ok(), "Running → {to:?}");
            assert_eq!(m.state(), to);
        }
    }

    #[test]
    fn execution_waiting_retry_transitions_are_legal() {
        for to in [
            ExecutionState::Running, // retry fires
            ExecutionState::Stopping,
            ExecutionState::Cancelled,
            ExecutionState::Interrupted,
            ExecutionState::Failed,   // give-up edge
            ExecutionState::TimedOut, // give-up edge
        ] {
            let mut m = ExecutionStateMachine::new();
            assert!(m.transition(ExecutionState::Running).is_ok());
            assert!(m.transition(ExecutionState::WaitingRetry).is_ok());
            assert!(m.transition(to).is_ok(), "WaitingRetry → {to:?}");
            assert_eq!(m.state(), to);
        }
    }

    #[test]
    fn execution_stopping_transitions_are_legal() {
        for to in [
            ExecutionState::Cancelled, // normal user-stop path (exit code ignored)
            ExecutionState::Succeeded,
            ExecutionState::Failed,
            ExecutionState::TimedOut,
            ExecutionState::Interrupted,
        ] {
            let mut m = ExecutionStateMachine::new();
            assert!(m.transition(ExecutionState::Running).is_ok());
            assert!(m.transition(ExecutionState::Stopping).is_ok());
            assert!(m.transition(to).is_ok(), "Stopping → {to:?}");
            assert_eq!(m.state(), to);
        }
    }

    // -- ExecutionStateMachine: illegal transitions --------------------------

    #[test]
    fn execution_terminal_states_reject_every_transition() {
        let terminals = [
            ExecutionState::Succeeded,
            ExecutionState::Failed,
            ExecutionState::TimedOut,
            ExecutionState::Cancelled,
            ExecutionState::Interrupted,
        ];
        for from in terminals {
            for to in all_execution_states() {
                let mut m = ExecutionStateMachine::from_state(from);
                assert!(
                    m.transition(to).is_err(),
                    "terminal {from:?} → {to:?} must be rejected"
                );
                // state unchanged after rejection
                assert_eq!(m.state(), from);
            }
        }
    }

    #[test]
    fn execution_illegal_specific_transitions_are_rejected() {
        // Starting → Succeeded is not legal (must pass through Running/Stopping)
        let mut m = ExecutionStateMachine::new();
        assert!(m.transition(ExecutionState::Succeeded).is_err());
        assert_eq!(m.state(), ExecutionState::Starting);

        // Starting → TimedOut / WaitingRetry are not legal either
        assert!(m.transition(ExecutionState::TimedOut).is_err());
        assert!(m.transition(ExecutionState::WaitingRetry).is_err());
        assert_eq!(m.state(), ExecutionState::Starting);

        // WaitingRetry → Succeeded is not legal (no live attempt to succeed)
        let mut m = ExecutionStateMachine::new();
        assert!(m.transition(ExecutionState::Running).is_ok());
        assert!(m.transition(ExecutionState::WaitingRetry).is_ok());
        assert!(m.transition(ExecutionState::Succeeded).is_err());
        assert_eq!(m.state(), ExecutionState::WaitingRetry);

        // Stopping → non-terminal re-entry is not legal
        // (Stopping → Stopping itself is an idempotent no-op, covered below)
        let mut m = ExecutionStateMachine::new();
        assert!(m.transition(ExecutionState::Running).is_ok());
        assert!(m.transition(ExecutionState::Stopping).is_ok());
        for to in [
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::WaitingRetry,
        ] {
            assert!(m.transition(to).is_err(), "Stopping → {to:?} must be rejected");
            assert_eq!(m.state(), ExecutionState::Stopping);
        }
    }

    #[test]
    fn execution_non_terminal_self_transition_is_idempotent() {
        // doc/01 §10.1: state transitions must be idempotent → re-applying the
        // same non-terminal transition is a no-op success.
        let mut m = ExecutionStateMachine::new();
        assert!(m.transition(ExecutionState::Starting).is_ok());
        assert_eq!(m.state(), ExecutionState::Starting);
        assert!(m.transition(ExecutionState::Running).is_ok());
        assert!(m.transition(ExecutionState::Running).is_ok());
        assert_eq!(m.state(), ExecutionState::Running);
    }

    // -- ExecutionStateMachine: no skip state -------------------------------

    #[test]
    fn execution_states_are_the_nine_documented_ones() {
        // doc/01 §8.2 lists nine execution states and none of them is
        // `skipped`: a skip (overlap or parallel limit) only ever produces a
        // `skipped` request with no Execution or Attempt (doc/03 §28.1).
        let all = all_execution_states();
        assert_eq!(all.len(), 9);
        for s in all {
            assert_ne!(
                serde_json::to_string(&s).unwrap(),
                "\"skipped\"",
                "{s:?} must not be a skip state"
            );
        }
        // the machine therefore has no way to become "skipped": the terminal
        // set is exactly the four failure/cancel terminals
        for from in all {
            let mut m = ExecutionStateMachine::from_state(from);
            if from.is_terminal() {
                for to in all {
                    assert!(
                        m.transition(to).is_err(),
                        "terminal {from:?} must reject {to:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn execution_waiting_retry_counts_as_active() {
        let mut m = ExecutionStateMachine::new();
        assert!(m.transition(ExecutionState::Running).is_ok());
        assert!(m.transition(ExecutionState::WaitingRetry).is_ok());
        // waiting_retry is still an active execution (doc/01 §6.2)
        assert!(m.is_active());
        assert!(!m.is_terminal());
        assert_eq!(m.state(), ExecutionState::WaitingRetry);
    }

    // -- AttemptStateMachine -------------------------------------------------

    #[test]
    fn attempt_new_starts_at_created() {
        let m = AttemptStateMachine::new();
        assert_eq!(m.state(), AttemptState::Created);
        assert!(m.is_active());
        assert!(!m.is_terminal());
    }

    #[test]
    fn attempt_created_transitions_are_legal() {
        for to in [AttemptState::Starting, AttemptState::Failed] {
            let mut m = AttemptStateMachine::new();
            assert!(m.transition(to).is_ok(), "Created → {to:?}");
            assert_eq!(m.state(), to);
        }
    }

    #[test]
    fn attempt_starting_transitions_are_legal() {
        for to in [
            AttemptState::Running,
            AttemptState::Stopping,
            AttemptState::Failed,
            AttemptState::Cancelled,
            AttemptState::Interrupted,
        ] {
            let mut m = AttemptStateMachine::new();
            assert!(m.transition(AttemptState::Starting).is_ok());
            assert!(m.transition(to).is_ok(), "Starting → {to:?}");
            assert_eq!(m.state(), to);
        }
    }

    #[test]
    fn attempt_running_transitions_are_legal() {
        for to in [
            AttemptState::Stopping,
            AttemptState::Succeeded,
            AttemptState::Failed,
            AttemptState::TimedOut,
            AttemptState::Cancelled,
            AttemptState::Interrupted,
        ] {
            let mut m = AttemptStateMachine::new();
            assert!(m.transition(AttemptState::Starting).is_ok());
            assert!(m.transition(AttemptState::Running).is_ok());
            assert!(m.transition(to).is_ok(), "Running → {to:?}");
            assert_eq!(m.state(), to);
        }
    }

    #[test]
    fn attempt_stopping_transitions_are_legal() {
        for to in [
            AttemptState::Cancelled,
            AttemptState::Succeeded,
            AttemptState::Failed,
            AttemptState::TimedOut,
            AttemptState::Interrupted,
        ] {
            let mut m = AttemptStateMachine::new();
            assert!(m.transition(AttemptState::Starting).is_ok());
            assert!(m.transition(AttemptState::Running).is_ok());
            assert!(m.transition(AttemptState::Stopping).is_ok());
            assert!(m.transition(to).is_ok(), "Stopping → {to:?}");
            assert_eq!(m.state(), to);
        }
    }

    #[test]
    fn attempt_terminal_states_reject_every_transition() {
        let terminals = [
            AttemptState::Succeeded,
            AttemptState::Failed,
            AttemptState::TimedOut,
            AttemptState::Cancelled,
            AttemptState::Interrupted,
        ];
        let all = [
            AttemptState::Created,
            AttemptState::Starting,
            AttemptState::Running,
            AttemptState::Stopping,
            AttemptState::Succeeded,
            AttemptState::Failed,
            AttemptState::TimedOut,
            AttemptState::Cancelled,
            AttemptState::Interrupted,
        ];
        for from in terminals {
            for to in all {
                let mut m = AttemptStateMachine::from_state(from);
                assert!(
                    m.transition(to).is_err(),
                    "terminal {from:?} → {to:?} must be rejected"
                );
                assert_eq!(m.state(), from);
            }
        }
    }

    #[test]
    fn attempt_illegal_specific_transitions_are_rejected() {
        // Created → Succeeded (skipping Starting) is illegal
        let mut m = AttemptStateMachine::new();
        assert!(m.transition(AttemptState::Succeeded).is_err());
        assert_eq!(m.state(), AttemptState::Created);

        // Created → Running / Stopping / TimedOut / Cancelled / Interrupted illegal
        assert!(m.transition(AttemptState::Running).is_err());
        assert!(m.transition(AttemptState::Stopping).is_err());
        assert!(m.transition(AttemptState::TimedOut).is_err());
        assert!(m.transition(AttemptState::Cancelled).is_err());
        assert!(m.transition(AttemptState::Interrupted).is_err());
        assert_eq!(m.state(), AttemptState::Created);

        // Starting → Succeeded is illegal (must pass through Running/Stopping)
        let mut m = AttemptStateMachine::new();
        assert!(m.transition(AttemptState::Starting).is_ok());
        assert!(m.transition(AttemptState::Succeeded).is_err());
        assert!(m.transition(AttemptState::Created).is_err()); // no backwards edge
        assert_eq!(m.state(), AttemptState::Starting);

        // Running → Created / Starting illegal (no backwards edges)
        let mut m = AttemptStateMachine::new();
        assert!(m.transition(AttemptState::Starting).is_ok());
        assert!(m.transition(AttemptState::Running).is_ok());
        assert!(m.transition(AttemptState::Created).is_err());
        assert!(m.transition(AttemptState::Starting).is_err());
        assert_eq!(m.state(), AttemptState::Running);
    }

    #[test]
    fn attempt_non_terminal_self_transition_is_idempotent() {
        let mut m = AttemptStateMachine::new();
        assert!(m.transition(AttemptState::Created).is_ok());
        assert_eq!(m.state(), AttemptState::Created);
        assert!(m.transition(AttemptState::Starting).is_ok());
        assert!(m.transition(AttemptState::Starting).is_ok());
        assert_eq!(m.state(), AttemptState::Starting);
    }

    #[test]
    fn attempt_is_active_for_non_terminal_states() {
        for state in [
            AttemptState::Created,
            AttemptState::Starting,
            AttemptState::Running,
            AttemptState::Stopping,
        ] {
            let m = AttemptStateMachine::from_state(state);
            assert!(m.is_active(), "{state:?} must be active");
            assert!(!m.is_terminal(), "{state:?} must not be terminal");
        }
        for state in [
            AttemptState::Succeeded,
            AttemptState::Failed,
            AttemptState::TimedOut,
            AttemptState::Cancelled,
            AttemptState::Interrupted,
        ] {
            let m = AttemptStateMachine::from_state(state);
            assert!(!m.is_active(), "{state:?} must not be active");
            assert!(m.is_terminal(), "{state:?} must be terminal");
        }
    }
}
