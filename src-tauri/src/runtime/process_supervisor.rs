//! Windows process supervision: suspended creation, Job Object binding before
//! resume, independent stdout/stderr draining through [`LineFramer`],
//! cooperative cancellation files and grace-period Job Object termination
//! (doc/01 §6.4–6.7, doc/02 §9.2–9.4, doc/03 §5–9).
//!
//! The supervisor never accepts raw command strings: [`LaunchSpec`] can only be
//! built from a confirmed [`ResolvedExecutable`], its frozen argument array,
//! a canonical working directory and the injected `PM_*` environment from the
//! context builder. Arguments are quoted into a `CreateProcessW` command line
//! and are never interpreted by a shell.
mod cancel;
mod process;
mod spec;
mod spawn;
mod streams;
mod types;

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;

pub use process::ManagedProcess;
#[allow(unused_imports)]
pub use spec::{format_command_line, LaunchSpec};
pub use spawn::spawn;
pub use streams::LineObserver;
#[allow(unused_imports)]
pub use types::{
    CancelReason, CancelRequest, DrainStats, JOB_TERMINATED_EXIT_CODE, LAUNCH_FAILURE_EXIT_CODE,
    LaunchError, NATURAL_EXIT_DRAIN_TIMEOUT, ProcessOutcome, StopMode,
};
