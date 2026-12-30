//! Service supervision state machine and recovery budget model
//! (doc/01 搂8.4, doc/02 搂11). Pure 鈥?no I/O, no runtime dependencies.
//!
//! All service state changes must go through [`ServiceStateMachine`];
//! illegal transitions return [`TransitionError`] and leave the state
//! unchanged. Recovery budget accounting lives in [`RecoveryState`] 鈥?//! timing (ready-stable windows, backoff timers) belongs to the runtime
//! layer, which calls the pure methods here.

use super::task_state::TransitionError;
use serde::{Deserialize, Serialize};

/// Service lifecycle state (doc/01 搂8.4). Serialized snake_case to match
/// the spec strings (`running_not_ready`, `start_failed`, 鈥?.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    Stopped,
    Starting,
    Ready,
    RunningNotReady,
    StartFailed,
    Crashed,
    WaitingRestart,
    Stopping,
    RestartFailed,
}

impl ServiceState {
    /// `Stopped | RestartFailed` 鈥?the session/chain is over: no event
    /// transitions apply; only the documented user-command exits remain
    /// (see [`ServiceStateMachine::transition`]).
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Stopped | Self::RestartFailed)
    }

    /// A session that owns (or is acquiring) the process:
    /// `Starting | RunningNotReady | Ready | Stopping`.
    pub fn is_running_like(&self) -> bool {
        matches!(
            self,
            Self::Starting | Self::RunningNotReady | Self::Ready | Self::Stopping
        )
    }

    /// States in which a `ready` event can still land in this session
    /// (ignoring the stop-race flag checked by the machine):
    /// `Starting | RunningNotReady`.
    pub fn can_receive_ready(&self) -> bool {
        matches!(self, Self::Starting | Self::RunningNotReady)
    }
}

/// State machine for service supervision (doc/01 搂8.4, doc/02 搂11).
///
/// All service state changes must go through this machine; illegal
/// transitions return [`TransitionError`] and leave the state unchanged.
/// Non-terminal self-transitions are idempotent no-op successes. The
/// terminal states (`Stopped`, `RestartFailed`) latch against events and
/// reject re-entry (their own id); the only edges leaving them are the
/// documented user commands `Stopped 鈫?Starting` and
/// `RestartFailed 鈫?Stopped | Starting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceStateMachine {
    state: ServiceState,
    /// Set when the machine enters `Stopping`; cleared only when a new
    /// session starts (`Starting` entry). While set, `ready` events are
    /// rejected from **any** state (stop/ready race rule, doc/02 搂11:
    /// 鈥滃仠姝㈠凡鍙楃悊鍚庡埌杈剧殑 ready 琚拷鐣モ€?.
    stop_requested: bool,
    /// Auto-restart is opt-in (doc/01 搂6.3: 鏀寔鍙€夎嚜鍔ㄩ噸鍚紝榛樿鍏抽棴).
    /// While off, failures retain their `start_failed` / `crashed` state
    /// and the recovery budget is never touched (doc/02 搂11); the flag
    /// gates exactly the `StartFailed | Crashed 鈫?WaitingRestart` hand-off.
    auto_restart_enabled: bool,
}

impl ServiceStateMachine {
    /// A service that has never been started begins `Stopped` with
    /// auto-restart disabled (the documented default).
    pub fn new() -> Self {
        Self {
            state: ServiceState::Stopped,
            stop_requested: false,
            auto_restart_enabled: false,
        }
    }

    /// Build a machine around an existing state (e.g. rehydrated from the
    /// database). A rehydrated `Stopping` implies the stop was already
    /// accepted, so the stop-race flag comes back set. The auto-restart
    /// flag is configuration, not state 鈥?pass it explicitly via
    /// [`with_auto_restart`](Self::with_auto_restart).
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn from_state(state: ServiceState) -> Self {
        Self {
            state,
            stop_requested: state == ServiceState::Stopping,
            auto_restart_enabled: false,
        }
    }

    /// Builder: carry the configured auto-restart flag (doc/01 搂6.3).
    pub fn with_auto_restart(mut self, enabled: bool) -> Self {
        self.auto_restart_enabled = enabled;
        self
    }

    /// Reconfigure the auto-restart flag at runtime (doc/01 搂6.3).
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn set_auto_restart_enabled(&mut self, enabled: bool) {
        self.auto_restart_enabled = enabled;
    }

    /// Whether auto-restart is currently enabled (default: off).
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn auto_restart_enabled(&self) -> bool {
        self.auto_restart_enabled
    }

    /// Current state.
    pub fn state(&self) -> ServiceState {
        self.state
    }

    /// Whether a stop has been accepted for the current session (see the
    /// stop/ready race rule on [`on_ready`](Self::on_ready)).
    pub fn stop_requested(&self) -> bool {
        self.stop_requested
    }

    /// Attempt a transition. Illegal transitions return [`TransitionError`]
    /// without changing the state. Non-terminal self-transitions are
    /// idempotent no-op successes. Terminal states (`Stopped`,
    /// `RestartFailed`) reject re-entry (their own id) and every target
    /// other than their documented exit edges (`Stopped 鈫?Starting`,
    /// `RestartFailed 鈫?Stopped | Starting` 鈥?user commands per doc/01 搂8.4).
    /// Entering `Stopping` raises the stop flag; entering `Starting` clears
    /// it (a new session begins). The `StartFailed | Crashed 鈫?WaitingRestart`
    /// recovery hand-off additionally requires
    /// [`auto_restart_enabled`](Self::auto_restart_enabled).
    pub fn transition(
        &mut self,
        to: ServiceState,
    ) -> Result<(), TransitionError<ServiceState>> {
        let from = self.state;
        if from == to {
            // idempotent no-op on active states; terminal states reject
            // re-entry (doc/01 搂10.1 idempotency vs. terminal latch)
            return if from.is_terminal() {
                Err(TransitionError { from, to })
            } else {
                Ok(())
            };
        }
        if !Self::is_legal(from, to, self.auto_restart_enabled) {
            return Err(TransitionError { from, to });
        }
        self.state = to;
        match to {
            ServiceState::Stopping => self.stop_requested = true,
            ServiceState::Starting => self.stop_requested = false, // new session
            _ => {}
        }
        Ok(())
    }

    /// Deliver a valid `ready` event for the current session.
    ///
    /// Stop/ready race rule: once a stop has been accepted
    /// (`stop_requested`), a late `ready` is **rejected** from any state 鈥?    /// the state is left unchanged. Otherwise this is the ordinary
    /// `Starting | RunningNotReady 鈫?Ready` transition; from other states
    /// the transition itself is illegal and also returns `Err`.
    pub fn on_ready(&mut self) -> Result<(), TransitionError<ServiceState>> {
        if self.stop_requested {
            return Err(TransitionError {
                from: self.state,
                to: ServiceState::Ready,
            });
        }
        self.transition(ServiceState::Ready)
    }

    /// Start a new session: enter `Starting` from a session boundary
    /// (`Stopped`, `WaitingRestart` after backoff, or `RestartFailed` for a
    /// manual restart) and clear any lingering `stop_requested` flag.
    ///
    /// Idempotent when already `Starting`; rejected from mid-session states.
    /// Chain bookkeeping (a manual restart creates a **new**
    /// [`RecoveryState`] chain) happens outside this machine.
    pub fn begin_session(&mut self) -> Result<(), TransitionError<ServiceState>> {
        if self.state == ServiceState::Starting {
            self.stop_requested = false;
            return Ok(());
        }
        self.transition(ServiceState::Starting)
    }

    /// Classify an unsolicited process exit of the live session and apply
    /// the auto-restart policy (doc/01 搂6.3/搂8.4, doc/02 搂11).
    ///
    /// Only `Starting | RunningNotReady | Ready` are live session states:
    /// the exit is classified `StartFailed` before ready and `Crashed`
    /// from `Ready` (doc/01 搂8.4). Anywhere else returns
    /// [`TransitionError`] with the state and the recovery budget
    /// untouched.
    ///
    /// * Auto-restart **off** (default): the classified failure state is
    ///   retained and the recovery budget is never consumed 鈥?no recovery
    ///   cycle starts (doc/01 搂6.3 鍏抽棴鑷姩閲嶅惎鏃跺け璐ュ悗淇濈暀 start_failed/crashed).
    /// * Auto-restart **on**: the budget decides 鈥?available 鈫?hand off to
    ///   `WaitingRestart` ([`FailureOutcome::RestartScheduled`], budget
    ///   consumed by [`RecoveryState::on_failure`]); exhausted (or
    ///   `max_restarts == 0`) 鈫?`RestartFailed`
    ///   ([`FailureOutcome::Exhausted`], budget untouched).
    pub fn on_process_exit(
        &mut self,
        recovery: &mut RecoveryState,
    ) -> Result<FailureOutcome, TransitionError<ServiceState>> {
        let failure = match self.state {
            ServiceState::Starting | ServiceState::RunningNotReady => ServiceState::StartFailed,
            ServiceState::Ready => ServiceState::Crashed,
            // no live session owns this process 鈥?nothing to classify
            from => {
                return Err(TransitionError {
                    from,
                    to: ServiceState::Crashed,
                })
            }
        };
        // enter the classified failure state first (always a legal edge
        // from a live session state, regardless of the auto-restart flag)
        self.transition(failure)?;
        if !self.auto_restart_enabled {
            // doc/01 搂6.3: retain the failure, spend no recovery budget
            return Ok(FailureOutcome::Retained { state: failure });
        }
        match recovery.on_failure() {
            RecoveryDecision::ScheduleRestart {
                backoff_secs,
                next_restart_attempt,
            } => {
                self.transition(ServiceState::WaitingRestart)?;
                Ok(FailureOutcome::RestartScheduled {
                    backoff_secs,
                    next_restart_attempt,
                })
            }
            RecoveryDecision::FailFinal => {
                self.transition(ServiceState::RestartFailed)?;
                Ok(FailureOutcome::Exhausted)
            }
        }
    }

    /// `Starting | RunningNotReady | Ready | Stopping`.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn is_running_like(&self) -> bool {
        self.state.is_running_like()
    }

    /// Whether a `ready` event could still be accepted right now
    /// (no stop accepted, and the session can still become ready).
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn can_receive_ready(&self) -> bool {
        !self.stop_requested && self.state.can_receive_ready()
    }

    /// `Stopped | RestartFailed` 鈥?no active session; only the documented
    /// user-command exits (see [`transition`](Self::transition)) remain.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    /// Legal transitions (doc/01 搂8.4 / doc/02 搂11). Note the exit
    /// classifications: an unsolicited process exit is `StartFailed` during
    /// `Starting | RunningNotReady` and `Crashed` from `Ready` (even with
    /// exit code 0). `Stopped` and `RestartFailed` are terminal for
    /// *events* 鈥?they only expose the documented exit edges, which are
    /// user commands: `Stopped 鈫?Starting`, and `RestartFailed 鈫?Stopped`
    /// (dismiss) | `Starting` (manual restart 鈥?the caller creates a new
    /// [`RecoveryState`] chain for it; this machine models no chain state).
    ///
    /// The recovery hand-off `StartFailed | Crashed 鈫?WaitingRestart`
    /// exists only while auto-restart is enabled (doc/01 搂6.3 榛樿鍏抽棴);
    /// `StartFailed | Crashed 鈫?RestartFailed` stays legal as the
    /// dismiss / chain-over path either way.
    fn is_legal(from: ServiceState, to: ServiceState, auto_restart_enabled: bool) -> bool {
        use ServiceState::*;
        match from {
            Stopped => matches!(to, Starting),
            Starting => matches!(to, Ready | RunningNotReady | StartFailed | Stopping),
            RunningNotReady => matches!(to, Ready | StartFailed | Stopping),
            Ready => matches!(to, Crashed | Stopping),
            // strict per spec: failures only hand off to the recovery chain
            // when auto-restart is on; the dismiss path stays open
            StartFailed | Crashed => {
                matches!(to, RestartFailed)
                    || (auto_restart_enabled && matches!(to, WaitingRestart))
            }
            WaitingRestart => matches!(to, Starting | Stopped),
            Stopping => matches!(to, Stopped),
            RestartFailed => matches!(to, Stopped | Starting),
        }
    }
}

impl Default for ServiceStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

/// Pure recovery-budget accounting for one service recovery chain
/// (doc/01 搂8.4 / doc/02 搂11). No timers here 鈥?the runtime layer owns
/// timing and calls these methods.
///
/// Notification contract for the caller (doc/02 搂11):
/// - `notified_cycle_start` flips `false 鈫?true` on the **first** scheduled
///   failure of a cycle 鈫?send the 鈥渞ecovery cycle started鈥?notification;
///   failures where it is already `true` only record an Activity entry.
/// - [`on_failure`](Self::on_failure) returning [`RecoveryDecision::FailFinal`]
///   means 鈥渘otify exhaustion鈥?鈥?except when `max_restarts == 0`, where the
///   first failure is already `FailFinal` and the flag was never raised:
///   the caller must **merge** cycle-start and exhaustion into a single
///   notification (deduplicated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryState {
    /// Max auto-restart sessions per stable window, `0..=10` (default 3).
    pub max_restarts: u32,
    /// Monotonic session ordinal within the chain; initial 0. Never reset
    /// by a stable window 鈥?only a new chain (manual restart) resets it.
    pub restart_attempt: u32,
    /// Auto-restart sessions created/scheduled in the current stable window.
    pub restart_budget_used: u32,
    /// Seconds of ready-stability required to clear the budget, `60..=86400`.
    pub stable_reset_seconds: u64,
    /// Backoff ladder in seconds: 1..=10 items, each `1..=3600`. When the
    /// attempt index exceeds the length, the **last** item repeats.
    pub backoff_seconds: Vec<u64>,
    /// True once a failure in the current cycle has been scheduled 鈥?    /// drives the once-per-cycle notification (see type docs).
    pub notified_cycle_start: bool,
}

/// Outcome of [`RecoveryState::on_failure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryDecision {
    /// Budget was available: a new session is scheduled after `backoff_secs`.
    /// `next_restart_attempt` is the incremented `restart_attempt` the
    /// scheduled session will carry.
    ScheduleRestart {
        backoff_secs: u64,
        next_restart_attempt: u32,
    },
    /// Budget exhausted (or `max_restarts == 0`): no more auto-restarts.
    FailFinal,
}

/// Outcome of [`ServiceStateMachine::on_process_exit`] (doc/01 搂6.3,
/// doc/02 搂11): what happened to the failure and to the recovery budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureOutcome {
    /// Auto-restart disabled: the classified failure state is retained
    /// and no recovery budget was consumed.
    Retained { state: ServiceState },
    /// Auto-restart enabled with budget available: the machine handed off
    /// to `WaitingRestart`; the budget was consumed by
    /// [`RecoveryState::on_failure`].
    RestartScheduled {
        backoff_secs: u64,
        next_restart_attempt: u32,
    },
    /// Auto-restart enabled but the budget is exhausted (or
    /// `max_restarts == 0`): `RestartFailed`, budget untouched.
    Exhausted,
}

impl RecoveryState {
    /// Fresh recovery chain: counters and notification flag start at zero.
    pub fn new_chain(
        max_restarts: u32,
        stable_reset_seconds: u64,
        backoff_seconds: Vec<u64>,
    ) -> Self {
        Self {
            max_restarts,
            restart_attempt: 0,
            restart_budget_used: 0,
            stable_reset_seconds,
            backoff_seconds,
            notified_cycle_start: false,
        }
    }

    /// Record a session failure and decide whether to auto-restart.
    ///
    /// While `restart_budget_used < max_restarts`: increments the budget and
    /// `restart_attempt`, raises `notified_cycle_start`, and returns
    /// [`RecoveryDecision::ScheduleRestart`] with the backoff at index
    /// `restart_attempt - 1` (clamped to the last ladder element 鈥?the last
    /// value repeats). Otherwise returns `FailFinal` **without** touching any
    /// counter or flag.
    ///
    /// With `max_restarts == 0` the very first failure is `FailFinal` and
    /// `notified_cycle_start` stays `false` 鈥?see the type-level
    /// notification contract: the caller merges that one failure into a
    /// single notification.
    ///
    /// Assumes [`validate`](Self::validate) passed; a hand-built state with
    /// an empty ladder yields `backoff_secs == 0`.
    pub fn on_failure(&mut self) -> RecoveryDecision {
        if self.restart_budget_used < self.max_restarts {
            self.restart_budget_used += 1;
            self.restart_attempt += 1;
            self.notified_cycle_start = true;
            let idx = (self.restart_attempt - 1) as usize; // >= 1 here
            let backoff_secs = self
                .backoff_seconds
                .get(idx)
                .copied()
                .or_else(|| self.backoff_seconds.last().copied())
                .unwrap_or(0);
            RecoveryDecision::ScheduleRestart {
                backoff_secs,
                next_restart_attempt: self.restart_attempt,
            }
        } else {
            RecoveryDecision::FailFinal
        }
    }

    /// The service stayed `Ready` for the configured stable window: clear
    /// the restart budget and re-arm the notification cycle.
    /// `restart_attempt` is **not** reset (monotonic within the chain).
    /// Timing lives in the runtime layer; this is the pure bookkeeping.
    pub fn mark_stable_window_elapsed(&mut self) {
        self.restart_budget_used = 0;
        self.notified_cycle_start = false;
    }

    /// Restarts left in the current stable window
    /// (`max_restarts - restart_budget_used`, saturating at 0).
    pub fn remaining(&self) -> u32 {
        self.max_restarts.saturating_sub(self.restart_budget_used)
    }

    /// Field-range validation (doc/01 搂8.4): `max_restarts` `0..=10`,
    /// ladder `1..=10` items each `1..=3600`, `stable_reset_seconds`
    /// `60..=86400`.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn validate(&self) -> Result<(), String> {
        if self.max_restarts > 10 {
            return Err(format!(
                "max_restarts must be within 0..=10, got {}",
                self.max_restarts
            ));
        }
        if !(1..=10).contains(&self.backoff_seconds.len()) {
            return Err(format!(
                "backoff_seconds must have 1..=10 items, got {}",
                self.backoff_seconds.len()
            ));
        }
        for (i, &secs) in self.backoff_seconds.iter().enumerate() {
            if !(1..=3600).contains(&secs) {
                return Err(format!(
                    "backoff_seconds[{i}] must be within 1..=3600, got {secs}"
                ));
            }
        }
        if !(60..=86400).contains(&self.stable_reset_seconds) {
            return Err(format!(
                "stable_reset_seconds must be within 60..=86400, got {}",
                self.stable_reset_seconds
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

    fn all_service_states() -> [ServiceState; 9] {
        [
            ServiceState::Stopped,
            ServiceState::Starting,
            ServiceState::Ready,
            ServiceState::RunningNotReady,
            ServiceState::StartFailed,
            ServiceState::Crashed,
            ServiceState::WaitingRestart,
            ServiceState::Stopping,
            ServiceState::RestartFailed,
        ]
    }

    // -- ServiceStateMachine: basics ----------------------------------------

    #[test]
    fn machine_new_starts_stopped() {
        let m = ServiceStateMachine::new();
        assert_eq!(m.state(), ServiceState::Stopped);
        assert!(!m.stop_requested());
        assert!(m.is_terminal());
        assert!(!m.is_running_like());
        assert!(!m.can_receive_ready());
        // auto-restart is opt-in (doc/01 搂6.3 鏀寔鍙€夎嚜鍔ㄩ噸鍚紝榛樿鍏抽棴)
        assert!(!m.auto_restart_enabled(), "auto-restart must default to off");
    }

    // -- ServiceStateMachine: full legal transition table -------------------
    // (with auto-restart enabled 鈥?the recovery hand-off edges
    //  StartFailed | Crashed 鈫?waiting_restart require the flag)

    #[test]
    fn machine_legal_transition_table() {
        let legal = [
            (ServiceState::Stopped, ServiceState::Starting),
            (ServiceState::Starting, ServiceState::Ready),
            (ServiceState::Starting, ServiceState::RunningNotReady),
            (ServiceState::Starting, ServiceState::StartFailed),
            (ServiceState::Starting, ServiceState::Stopping),
            (ServiceState::RunningNotReady, ServiceState::Ready),
            (ServiceState::RunningNotReady, ServiceState::StartFailed),
            (ServiceState::RunningNotReady, ServiceState::Stopping),
            (ServiceState::Ready, ServiceState::Crashed),
            (ServiceState::Ready, ServiceState::Stopping),
            (ServiceState::StartFailed, ServiceState::WaitingRestart),
            (ServiceState::StartFailed, ServiceState::RestartFailed),
            (ServiceState::Crashed, ServiceState::WaitingRestart),
            (ServiceState::Crashed, ServiceState::RestartFailed),
            (ServiceState::WaitingRestart, ServiceState::Starting),
            (ServiceState::WaitingRestart, ServiceState::Stopped),
            (ServiceState::Stopping, ServiceState::Stopped),
            (ServiceState::RestartFailed, ServiceState::Stopped),
            (ServiceState::RestartFailed, ServiceState::Starting),
        ];
        for (from, to) in legal {
            let mut m = ServiceStateMachine::from_state(from).with_auto_restart(true);
            assert!(m.transition(to).is_ok(), "{from:?} 鈫?{to:?} must be legal");
            assert_eq!(m.state(), to, "{from:?} 鈫?{to:?} state after transition");
        }
    }

    // -- ServiceStateMachine: representative illegal transitions -------------

    #[test]
    fn machine_illegal_representative_transitions_are_rejected() {
        // Stopped 鈫?Ready skips Starting (and Stopped is terminal anyway)
        let mut m = ServiceStateMachine::from_state(ServiceState::Stopped);
        assert!(m.transition(ServiceState::Ready).is_err());
        assert_eq!(m.state(), ServiceState::Stopped);

        // Ready 鈫?StartFailed is wrong classification: an unsolicited exit
        // from Ready is a Crashed (doc/01 搂8.4: ready 鈫?crashed).
        let mut m = ServiceStateMachine::from_state(ServiceState::Ready);
        assert!(m.transition(ServiceState::StartFailed).is_err());
        assert_eq!(m.state(), ServiceState::Ready);

        // Starting 鈫?Crashed is wrong classification: exit before ready is
        // StartFailed, not Crashed.
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(m.transition(ServiceState::Crashed).is_err());
        assert_eq!(m.state(), ServiceState::Starting);

        // RunningNotReady 鈫?Stopped skips the Stopping grace path; an
        // unsolicited exit there is StartFailed (doc/01 搂8.4).
        let mut m = ServiceStateMachine::from_state(ServiceState::RunningNotReady);
        assert!(m.transition(ServiceState::Stopped).is_err());
        assert!(m.transition(ServiceState::Crashed).is_err());
        assert_eq!(m.state(), ServiceState::RunningNotReady);

        // Stopping only lands on Stopped
        let mut m = ServiceStateMachine::from_state(ServiceState::Stopping);
        for to in [
            ServiceState::Starting,
            ServiceState::Ready,
            ServiceState::RunningNotReady,
            ServiceState::StartFailed,
            ServiceState::Crashed,
            ServiceState::WaitingRestart,
            ServiceState::RestartFailed,
        ] {
            assert!(m.transition(to).is_err(), "Stopping 鈫?{to:?} must be rejected");
            assert_eq!(m.state(), ServiceState::Stopping);
        }

        // WaitingRestart cannot jump straight to Ready
        let mut m = ServiceStateMachine::from_state(ServiceState::WaitingRestart);
        assert!(m.transition(ServiceState::Ready).is_err());
        assert_eq!(m.state(), ServiceState::WaitingRestart);

        // StartFailed must pass through waiting_restart / restart_failed
        let mut m = ServiceStateMachine::from_state(ServiceState::StartFailed);
        assert!(m.transition(ServiceState::Starting).is_err());
        assert!(m.transition(ServiceState::Ready).is_err());
        assert_eq!(m.state(), ServiceState::StartFailed);
    }

    #[test]
    fn machine_terminal_states_reject_reentry_and_unlisted_targets() {
        // terminal states latch against events and re-entry, but keep their
        // documented exit edges (user commands, doc/01 搂8.4):
        //   Stopped 鈫?Starting; RestartFailed 鈫?Stopped | Starting
        let exits: [(ServiceState, &[ServiceState]); 2] = [
            (ServiceState::Stopped, &[ServiceState::Starting]),
            (
                ServiceState::RestartFailed,
                &[ServiceState::Stopped, ServiceState::Starting],
            ),
        ];
        for (from, allowed) in exits {
            for to in all_service_states() {
                let mut m = ServiceStateMachine::from_state(from);
                if allowed.contains(&to) {
                    assert!(
                        m.transition(to).is_ok(),
                        "terminal exit {from:?} 鈫?{to:?} must be legal"
                    );
                    assert_eq!(m.state(), to);
                    continue;
                }
                assert!(
                    m.transition(to).is_err(),
                    "terminal {from:?} 鈫?{to:?} must be rejected"
                );
                assert_eq!(m.state(), from, "state unchanged after rejection");
            }
        }
        // explicit re-entry checks (terminal self-transition is never a no-op)
        let mut m = ServiceStateMachine::from_state(ServiceState::Stopped);
        assert!(m.transition(ServiceState::Stopped).is_err());
        assert_eq!(m.state(), ServiceState::Stopped);
        let mut m = ServiceStateMachine::from_state(ServiceState::RestartFailed);
        assert!(m.transition(ServiceState::RestartFailed).is_err());
        assert_eq!(m.state(), ServiceState::RestartFailed);
        // terminal states reject every event helper too
        assert!(ServiceStateMachine::from_state(ServiceState::Stopped)
            .on_ready()
            .is_err());
        assert!(ServiceStateMachine::from_state(ServiceState::RestartFailed)
            .on_ready()
            .is_err());
    }

    #[test]
    fn machine_non_terminal_self_transition_is_idempotent() {
        for state in [
            ServiceState::Starting,
            ServiceState::RunningNotReady,
            ServiceState::Ready,
            ServiceState::StartFailed,
            ServiceState::Crashed,
            ServiceState::WaitingRestart,
            ServiceState::Stopping,
        ] {
            let mut m = ServiceStateMachine::from_state(state);
            assert!(m.transition(state).is_ok(), "{state:?} self-transition");
            assert_eq!(m.state(), state, "{state:?} state after self-transition");
            // and still able to take its legal edges afterwards
        }
        // spot-check a post-no-op legal edge
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(m.transition(ServiceState::Starting).is_ok());
        assert!(m.transition(ServiceState::Stopping).is_ok());
        assert_eq!(m.state(), ServiceState::Stopping);
    }

    // -- auto-restart switch & recovery hand-off (doc/01 搂6.3, doc/02 搂11) --

    #[test]
    fn auto_restart_flag_is_opt_in_and_persists_across_transitions() {
        let mut m = ServiceStateMachine::new();
        assert!(!m.auto_restart_enabled(), "auto-restart defaults to off");
        m.set_auto_restart_enabled(true);
        assert!(m.auto_restart_enabled());
        assert!(m.begin_session().is_ok());
        assert!(m.auto_restart_enabled(), "flag survives session start");
        // a rehydrated machine carries the configured flag explicitly
        let m = ServiceStateMachine::from_state(ServiceState::Starting).with_auto_restart(true);
        assert!(m.auto_restart_enabled());
    }

    #[test]
    fn recovery_handoff_edge_requires_auto_restart() {
        // disabled: the failure states are retained 鈥?no waiting_restart edge
        for from in [ServiceState::StartFailed, ServiceState::Crashed] {
            let mut m = ServiceStateMachine::from_state(from);
            assert!(!m.auto_restart_enabled());
            assert!(
                m.transition(ServiceState::WaitingRestart).is_err(),
                "{from:?} 鈫?waiting_restart must be blocked"
            );
            assert_eq!(m.state(), from, "failure state retained");
        }
        // enabled: the hand-off opens (the budget rules then apply)
        let mut m =
            ServiceStateMachine::from_state(ServiceState::StartFailed).with_auto_restart(true);
        assert!(m.transition(ServiceState::WaitingRestart).is_ok());
        assert_eq!(m.state(), ServiceState::WaitingRestart);
    }

    #[test]
    fn on_process_exit_disabled_retains_failure_and_spends_no_budget() {
        // auto-restart off (doc/01 搂6.3 榛樿鍏抽棴): the failure state is kept
        // and the recovery budget is never touched (doc/02 搂11)
        let mut m = ServiceStateMachine::new();
        let mut r = RecoveryState::new_chain(3, 300, vec![2, 4, 8]);
        assert!(m.begin_session().is_ok());
        assert!(m.on_ready().is_ok());
        assert_eq!(
            m.on_process_exit(&mut r),
            Ok(FailureOutcome::Retained {
                state: ServiceState::Crashed
            })
        );
        assert_eq!(m.state(), ServiceState::Crashed, "crash must be retained");
        assert_eq!(r.restart_budget_used, 0, "no budget consumed");
        assert_eq!(r.restart_attempt, 0);
        assert_eq!(r.remaining(), 3);
        assert!(!r.notified_cycle_start, "no recovery cycle was started");

        // an exit before ready is classified start_failed, likewise retained
        let mut m = ServiceStateMachine::new();
        let mut r = RecoveryState::new_chain(3, 300, vec![2, 4, 8]);
        assert!(m.begin_session().is_ok());
        assert_eq!(
            m.on_process_exit(&mut r),
            Ok(FailureOutcome::Retained {
                state: ServiceState::StartFailed
            })
        );
        assert_eq!(m.state(), ServiceState::StartFailed);
        assert_eq!(r.restart_budget_used, 0);
        assert!(!r.notified_cycle_start);
    }

    #[test]
    fn on_process_exit_enabled_schedules_then_exhausts_the_budget() {
        let mut m = ServiceStateMachine::new().with_auto_restart(true);
        let mut r = RecoveryState::new_chain(2, 300, vec![2, 4]);
        assert!(m.begin_session().is_ok());
        // failure 1 鈫?budget 1, waiting_restart, backoff ladder[0]
        assert_eq!(
            m.on_process_exit(&mut r),
            Ok(FailureOutcome::RestartScheduled {
                backoff_secs: 2,
                next_restart_attempt: 1
            })
        );
        assert_eq!(m.state(), ServiceState::WaitingRestart);
        assert_eq!(r.restart_budget_used, 1);
        // failure 2 鈫?budget 2 (max), waiting_restart, ladder[1]
        assert!(m.begin_session().is_ok());
        assert_eq!(
            m.on_process_exit(&mut r),
            Ok(FailureOutcome::RestartScheduled {
                backoff_secs: 4,
                next_restart_attempt: 2
            })
        );
        // failure 3 鈫?budget exhausted: restart_failed, budget untouched
        assert!(m.begin_session().is_ok());
        assert_eq!(m.on_process_exit(&mut r), Ok(FailureOutcome::Exhausted));
        assert_eq!(m.state(), ServiceState::RestartFailed);
        assert_eq!(r.restart_budget_used, 2, "exhaustion must not consume budget");
        assert_eq!(r.restart_attempt, 2);
    }

    #[test]
    fn on_process_exit_max_zero_is_final_without_consuming_budget() {
        let mut m = ServiceStateMachine::new().with_auto_restart(true);
        let mut r = RecoveryState::new_chain(0, 300, vec![5]);
        assert!(m.begin_session().is_ok());
        assert_eq!(m.on_process_exit(&mut r), Ok(FailureOutcome::Exhausted));
        assert_eq!(m.state(), ServiceState::RestartFailed);
        assert_eq!(r.restart_budget_used, 0);
        assert!(!r.notified_cycle_start, "caller merges the single notification");
    }

    #[test]
    fn on_process_exit_is_rejected_without_a_live_session() {
        for from in [
            ServiceState::Stopped,
            ServiceState::Stopping,
            ServiceState::WaitingRestart,
            ServiceState::StartFailed,
            ServiceState::Crashed,
            ServiceState::RestartFailed,
        ] {
            let mut m = ServiceStateMachine::from_state(from);
            let mut r = RecoveryState::new_chain(3, 300, vec![1]);
            assert!(m.on_process_exit(&mut r).is_err(), "on_process_exit from {from:?}");
            assert_eq!(m.state(), from, "state unchanged after rejection");
            assert_eq!(r.restart_budget_used, 0, "budget untouched after rejection");
        }
    }

    // -- stop / ready race rule ---------------------------------------------

    #[test]
    fn machine_stop_requested_set_when_entering_stopping() {
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(!m.stop_requested());
        assert!(m.transition(ServiceState::Stopping).is_ok());
        assert!(m.stop_requested());
        // flag survives the Stopping 鈫?Stopped grace-period completion
        assert!(m.transition(ServiceState::Stopped).is_ok());
        assert!(m.stop_requested(), "flag cleared only by begin_session");
    }

    #[test]
    fn machine_ready_after_stop_request_is_rejected() {
        // race: stop accepted, then ready arrives while Stopping
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(m.transition(ServiceState::Stopping).is_ok());
        assert!(m.on_ready().is_err(), "ready after stop request must fail");
        assert_eq!(m.state(), ServiceState::Stopping, "state unchanged");

        // race: stop completed, late ready still rejected (flag lingers)
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(m.transition(ServiceState::Stopping).is_ok());
        assert!(m.transition(ServiceState::Stopped).is_ok());
        assert!(m.on_ready().is_err(), "late ready after Stopped must fail");
        assert_eq!(m.state(), ServiceState::Stopped);

        // begin_session clears the flag 鈫?ready accepted again in new session
        assert!(m.begin_session().is_ok());
        assert!(!m.stop_requested());
        assert!(m.on_ready().is_ok());
        assert_eq!(m.state(), ServiceState::Ready);
    }

    #[test]
    fn machine_ready_accepted_while_running_not_ready() {
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(m.transition(ServiceState::RunningNotReady).is_ok());
        assert!(m.can_receive_ready());
        assert!(m.on_ready().is_ok(), "late ready in same session");
        assert_eq!(m.state(), ServiceState::Ready);
    }

    #[test]
    fn machine_on_ready_rejected_from_states_without_ready_edge() {
        // duplicate ready while already Ready: idempotent no-op success
        let mut m = ServiceStateMachine::from_state(ServiceState::Ready);
        assert!(m.on_ready().is_ok());
        assert_eq!(m.state(), ServiceState::Ready);
        // no stop requested, but Ready is simply illegal from these states
        for from in [ServiceState::Crashed, ServiceState::WaitingRestart, ServiceState::StartFailed] {
            let mut m = ServiceStateMachine::from_state(from);
            assert!(m.on_ready().is_err(), "on_ready from {from:?}");
            assert_eq!(m.state(), from);
        }
    }

    // -- begin_session -------------------------------------------------------

    #[test]
    fn machine_begin_session_enters_starting_and_clears_stop_flag() {
        // session boundaries: Stopped / WaitingRestart / RestartFailed
        for from in [
            ServiceState::Stopped,
            ServiceState::WaitingRestart,
            ServiceState::RestartFailed,
        ] {
            let mut m = ServiceStateMachine::from_state(from);
            assert!(m.begin_session().is_ok(), "begin_session from {from:?}");
            assert_eq!(m.state(), ServiceState::Starting);
            assert!(!m.stop_requested());
        }
        // a lingering stop flag (Stopping 鈫?Stopped) is cleared on re-entry
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(m.transition(ServiceState::Stopping).is_ok());
        assert!(m.transition(ServiceState::Stopped).is_ok());
        assert!(m.stop_requested());
        assert!(m.begin_session().is_ok());
        assert_eq!(m.state(), ServiceState::Starting);
        assert!(!m.stop_requested());
        // idempotent while already Starting
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(m.begin_session().is_ok());
        assert_eq!(m.state(), ServiceState::Starting);
        // rejected from states that are not session boundaries
        for from in [ServiceState::Ready, ServiceState::RunningNotReady, ServiceState::Stopping] {
            let mut m = ServiceStateMachine::from_state(from);
            assert!(m.begin_session().is_err(), "begin_session from {from:?}");
            assert_eq!(m.state(), from);
        }
    }

    // -- predicates ----------------------------------------------------------

    #[test]
    fn machine_is_running_like_covers_session_and_stopping() {
        for state in [
            ServiceState::Starting,
            ServiceState::RunningNotReady,
            ServiceState::Ready,
            ServiceState::Stopping,
        ] {
            assert!(
                ServiceStateMachine::from_state(state).is_running_like(),
                "{state:?} must be running-like"
            );
        }
        for state in [
            ServiceState::Stopped,
            ServiceState::StartFailed,
            ServiceState::Crashed,
            ServiceState::WaitingRestart,
            ServiceState::RestartFailed,
        ] {
            assert!(
                !ServiceStateMachine::from_state(state).is_running_like(),
                "{state:?} must not be running-like"
            );
        }
    }

    #[test]
    fn machine_can_receive_ready_only_before_stop() {
        assert!(ServiceStateMachine::from_state(ServiceState::Starting).can_receive_ready());
        assert!(
            ServiceStateMachine::from_state(ServiceState::RunningNotReady).can_receive_ready()
        );
        assert!(!ServiceStateMachine::from_state(ServiceState::Ready).can_receive_ready());
        assert!(!ServiceStateMachine::from_state(ServiceState::Stopping).can_receive_ready());
        assert!(!ServiceStateMachine::from_state(ServiceState::Stopped).can_receive_ready());
        // stop_requested forces false even if the state alone would allow it
        let mut m = ServiceStateMachine::from_state(ServiceState::Starting);
        assert!(m.transition(ServiceState::Stopping).is_ok());
        assert!(!m.can_receive_ready());
    }

    #[test]
    fn machine_is_terminal_partition() {
        for state in all_service_states() {
            let m = ServiceStateMachine::from_state(state);
            assert_eq!(
                m.is_terminal(),
                matches!(state, ServiceState::Stopped | ServiceState::RestartFailed),
                "{state:?} terminal classification"
            );
        }
    }

    // -- serde ---------------------------------------------------------------

    #[test]
    fn service_state_serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&ServiceState::RunningNotReady).unwrap(),
            "\"running_not_ready\""
        );
        assert_eq!(
            serde_json::to_string(&ServiceState::StartFailed).unwrap(),
            "\"start_failed\""
        );
        assert_eq!(
            serde_json::to_string(&ServiceState::RestartFailed).unwrap(),
            "\"restart_failed\""
        );
        let back: ServiceState = serde_json::from_str("\"waiting_restart\"").unwrap();
        assert_eq!(back, ServiceState::WaitingRestart);
    }

    // -- RecoveryState: construction ----------------------------------------

    #[test]
    fn recovery_new_chain_starts_fresh() {
        let r = RecoveryState::new_chain(3, 300, vec![2, 4, 8]);
        assert_eq!(r.max_restarts, 3);
        assert_eq!(r.restart_attempt, 0);
        assert_eq!(r.restart_budget_used, 0);
        assert_eq!(r.stable_reset_seconds, 300);
        assert_eq!(r.backoff_seconds, vec![2, 4, 8]);
        assert!(!r.notified_cycle_start);
        assert_eq!(r.remaining(), 3);
        assert!(r.validate().is_ok());
    }

    // -- RecoveryState: budget matrix ---------------------------------------

    #[test]
    fn recovery_budget_matrix_three_restarts() {
        let mut r = RecoveryState::new_chain(3, 300, vec![2, 4, 8]);
        // failure 1 鈫?schedule, budget 1, attempt 1, backoff[0]
        assert_eq!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart {
                backoff_secs: 2,
                next_restart_attempt: 1
            }
        );
        assert_eq!(r.restart_budget_used, 1);
        assert_eq!(r.restart_attempt, 1);
        assert_eq!(r.remaining(), 2);
        // failure 2 鈫?schedule, budget 2, attempt 2, backoff[1]
        assert_eq!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart {
                backoff_secs: 4,
                next_restart_attempt: 2
            }
        );
        assert_eq!(r.restart_budget_used, 2);
        assert_eq!(r.remaining(), 1);
        // failure 3 鈫?schedule, budget 3 (max), attempt 3, backoff[2]
        assert_eq!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart {
                backoff_secs: 8,
                next_restart_attempt: 3
            }
        );
        assert_eq!(r.restart_budget_used, 3);
        assert_eq!(r.remaining(), 0);
        // failure 4 鈫?budget exhausted: FailFinal, nothing incremented
        assert_eq!(r.on_failure(), RecoveryDecision::FailFinal);
        assert_eq!(r.restart_budget_used, 3, "budget must not exceed max");
        assert_eq!(r.restart_attempt, 3, "attempt must not increment on FailFinal");
        assert_eq!(r.remaining(), 0);
        // repeated failures keep returning FailFinal without side effects
        assert_eq!(r.on_failure(), RecoveryDecision::FailFinal);
        assert_eq!(r.restart_budget_used, 3);
    }

    #[test]
    fn recovery_max_zero_first_failure_is_final() {
        // contract: with max_restarts == 0 the first failure is also the
        // final failure 鈥?notified_cycle_start is NOT set, so the caller
        // must merge the cycle-start and exhaustion notifications into one.
        let mut r = RecoveryState::new_chain(0, 300, vec![5]);
        assert_eq!(r.on_failure(), RecoveryDecision::FailFinal);
        assert!(!r.notified_cycle_start);
        assert_eq!(r.restart_budget_used, 0);
        assert_eq!(r.restart_attempt, 0);
        assert_eq!(r.remaining(), 0);
        assert_eq!(r.on_failure(), RecoveryDecision::FailFinal);
        assert!(!r.notified_cycle_start);
    }

    #[test]
    fn recovery_backoff_repeats_last_item_when_index_exceeds_len() {
        // single-element ladder: always the same backoff
        let mut r = RecoveryState::new_chain(5, 300, vec![5]);
        for expected_attempt in 1..=5u32 {
            assert_eq!(
                r.on_failure(),
                RecoveryDecision::ScheduleRestart {
                    backoff_secs: 5,
                    next_restart_attempt: expected_attempt
                },
                "attempt {expected_attempt}"
            );
        }
        // two-element ladder: third attempt clamps to the last element
        let mut r = RecoveryState::new_chain(5, 300, vec![2, 4]);
        assert_eq!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart {
                backoff_secs: 2,
                next_restart_attempt: 1
            }
        );
        assert_eq!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart {
                backoff_secs: 4,
                next_restart_attempt: 2
            }
        );
        assert_eq!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart {
                backoff_secs: 4, // index 2 clamped to len-1 == 1
                next_restart_attempt: 3
            }
        );
    }

    #[test]
    fn recovery_remaining_never_negative() {
        // saturating: an over-consumed budget (defensive construction)
        // still reports 0 instead of underflowing
        let r = RecoveryState {
            max_restarts: 1,
            restart_attempt: 9,
            restart_budget_used: 5,
            stable_reset_seconds: 60,
            backoff_seconds: vec![1],
            notified_cycle_start: true,
        };
        assert_eq!(r.remaining(), 0);
        let r = RecoveryState::new_chain(3, 60, vec![1]);
        assert_eq!(r.remaining(), 3);
        let r = RecoveryState::new_chain(0, 60, vec![1]);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn recovery_stable_reset_clears_budget_and_flag_not_attempt() {
        let mut r = RecoveryState::new_chain(3, 300, vec![2, 4, 8]);
        assert!(matches!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart { .. }
        ));
        assert!(matches!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart { .. }
        ));
        assert_eq!(r.restart_budget_used, 2);
        assert_eq!(r.restart_attempt, 2);
        assert!(r.notified_cycle_start);

        r.mark_stable_window_elapsed();
        assert_eq!(r.restart_budget_used, 0, "budget resets after stable window");
        assert!(!r.notified_cycle_start, "notification cycle restarts");
        assert_eq!(r.restart_attempt, 2, "restart_attempt does NOT reset");
        assert_eq!(r.remaining(), 3);

        // next failure opens a new notification cycle; attempt keeps climbing
        // and the backoff index keeps clamping to the last element
        assert_eq!(
            r.on_failure(),
            RecoveryDecision::ScheduleRestart {
                backoff_secs: 8,
                next_restart_attempt: 3
            }
        );
        assert_eq!(r.restart_budget_used, 1);
        assert!(r.notified_cycle_start);
    }

    #[test]
    fn recovery_notification_flag_transitions() {
        let mut r = RecoveryState::new_chain(3, 300, vec![2, 4, 8]);
        assert!(!r.notified_cycle_start, "fresh chain: no cycle yet");
        // first failure of the cycle: false 鈫?true (caller notifies)
        r.on_failure();
        assert!(r.notified_cycle_start);
        // middle failures: already true 鈫?stays true (caller: Activity only)
        r.on_failure();
        assert!(r.notified_cycle_start);
        r.on_failure();
        assert!(r.notified_cycle_start);
        // budget exhausted: flag untouched (caller notifies exhaustion)
        r.on_failure();
        assert!(r.notified_cycle_start, "FailFinal leaves the flag alone");
        // stable window elapsed: false again 鈫?next failure re-notifies
        r.mark_stable_window_elapsed();
        assert!(!r.notified_cycle_start);
        r.on_failure();
        assert!(r.notified_cycle_start, "new cycle re-arms the notification");
    }

    // -- RecoveryState: validate() ------------------------------------------

    #[test]
    fn recovery_validate_boundaries() {
        // valid minimum
        let r = RecoveryState::new_chain(0, 60, vec![1]);
        assert!(r.validate().is_ok());
        // valid maximum
        let r = RecoveryState::new_chain(10, 86400, vec![3600; 10]);
        assert!(r.validate().is_ok());

        // max_restarts out of 0..=10
        assert!(RecoveryState::new_chain(11, 60, vec![1]).validate().is_err());

        // backoff: empty rejected
        assert!(RecoveryState::new_chain(3, 60, vec![]).validate().is_err());
        // backoff: 11 items rejected, 10 accepted
        assert!(
            RecoveryState::new_chain(3, 60, vec![1; 11])
                .validate()
                .is_err()
        );
        assert!(RecoveryState::new_chain(3, 60, vec![1; 10]).validate().is_ok());
        // backoff item bounds: 0 and 3601 rejected, 1 and 3600 accepted
        assert!(
            RecoveryState::new_chain(3, 60, vec![0, 2])
                .validate()
                .is_err()
        );
        assert!(
            RecoveryState::new_chain(3, 60, vec![3601])
                .validate()
                .is_err()
        );
        assert!(RecoveryState::new_chain(3, 60, vec![1, 3600]).validate().is_ok());

        // stable_reset_seconds bounds: 59 / 86401 rejected, 60 / 86400 accepted
        assert!(RecoveryState::new_chain(3, 59, vec![1]).validate().is_err());
        assert!(RecoveryState::new_chain(3, 86401, vec![1]).validate().is_err());
        assert!(RecoveryState::new_chain(3, 60, vec![1]).validate().is_ok());
        assert!(RecoveryState::new_chain(3, 86400, vec![1]).validate().is_ok());
    }
}
