//! Manual service lifecycle orchestration: start/stop/restart commands,
//! supervisor registry, shutdown hand-off and notification listeners.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(test))]
use std::time::Duration as StdDuration;

use crate::infrastructure::db::Database;
use crate::runtime::service_supervisor::{
    ServiceSnapshot, ServiceSupervisor, ServiceSupervisorHost, ServiceTrigger,
};

use super::error::{map_supervisor_error, ServiceError};
use super::session::ServiceHost;
use super::types::{
    load_service_target, supervisor_policy, ServiceComponents, ServiceHostContext,
    ServiceNotificationListener, ServiceTarget,
};
#[cfg(test)]
use super::types::{ServiceEventHook, ServicePersistHook};
struct ServiceServiceInner {
    ctx: Arc<ServiceHostContext>,
    supervisors: Mutex<HashMap<String, Arc<ServiceSupervisor>>>,
    shutting_down: AtomicBool,
}

#[derive(Clone)]
pub struct ServiceService {
    inner: Arc<ServiceServiceInner>,
}

impl ServiceService {
    pub fn new(
        db: Arc<Database>,
        data_dir: impl Into<PathBuf>,
        components: ServiceComponents,
    ) -> Self {
        #[cfg(test)]
        let wait_budget = components.wait_budget;
        #[cfg(not(test))]
        let wait_budget: Option<StdDuration> = None;
        let ctx = Arc::new(ServiceHostContext {
            db,
            data_dir: data_dir.into(),
            host: components.host,
            clock: components.clock,
            factory: components.factory,
            ai_gateway: components.ai_gateway,
            wait_budget,
            event_hook: Mutex::new(None),
            persist_hook: Mutex::new(None),
            listeners: Mutex::new(Vec::new()),
            next_listener_id: AtomicU64::new(1),
        });
        Self {
            inner: Arc::new(ServiceServiceInner {
                ctx,
                supervisors: Mutex::new(HashMap::new()),
                shutting_down: AtomicBool::new(false),
            }),
        }
    }

    fn supervisor_for(&self, registration_id: &str, service_id: &str) -> Arc<ServiceSupervisor> {
        let mut map = self
            .inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(supervisor) = map.get(registration_id) {
            return supervisor.clone();
        }
        let host: Arc<dyn ServiceSupervisorHost> = Arc::new(ServiceHost {
            ctx: self.inner.ctx.clone(),
            registration_id: registration_id.to_string(),
            service_id: service_id.to_string(),
        });
        let supervisor = Arc::new(match self.inner.ctx.wait_budget {
            Some(wait_budget) => ServiceSupervisor::spawn_with_wait_budget(
                host,
                self.inner.ctx.factory.clone(),
                self.inner.ctx.clock.clone(),
                wait_budget,
            ),
            None => ServiceSupervisor::spawn(
                host,
                self.inner.ctx.factory.clone(),
                self.inner.ctx.clock.clone(),
            ),
        });
        map.insert(registration_id.to_string(), supervisor.clone());
        supervisor
    }

    fn existing_supervisor(&self, registration_id: &str) -> Option<Arc<ServiceSupervisor>> {
        self.inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(registration_id)
            .cloned()
    }

    fn require_target(&self, registration_id: &str) -> Result<ServiceTarget, ServiceError> {
        let target = load_service_target(&self.inner.ctx.db, registration_id)?
            .ok_or_else(|| ServiceError::not_found("service target not found"))?;
        if !target.is_runnable() {
            return Err(ServiceError::unavailable(
                "service target is not available or not trusted",
            ));
        }
        target
            .policy
            .validate()
            .map_err(ServiceError::invalid_argument)?;
        Ok(target)
    }

    pub fn begin_shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.shutting_down.load(Ordering::SeqCst)
    }

    /// Non-blocking cooperative stop request for every live supervisor
    /// (shutdown reason); does not wait for actor responses.
    pub fn request_shutdown_stop(&self) {
        let supervisors = self
            .inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for supervisor in supervisors {
            supervisor.request_stop(crate::runtime::process_supervisor::CancelReason::Shutdown);
        }
    }

    /// Out-of-band forced shutdown after the global deadline: asks every
    /// supervisor to terminate its owned process tree and clean up.
    pub fn force_shutdown(&self) {
        let supervisors = self
            .inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for supervisor in supervisors {
            supervisor.request_shutdown();
        }
    }

    pub fn start(
        &self,
        registration_id: &str,
        trigger: ServiceTrigger,
    ) -> Result<ServiceSnapshot, ServiceError> {
        if self.is_shutting_down() {
            return Err(ServiceError::conflict("application is shutting down"));
        }
        let target = self.require_target(registration_id)?;
        let supervisor = self.supervisor_for(registration_id, &target.service_id);
        supervisor
            .start(&supervisor_policy(&target.policy), trigger)
            .map_err(map_supervisor_error)
    }

    pub fn start_manual(&self, registration_id: &str) -> Result<ServiceSnapshot, ServiceError> {
        self.start(registration_id, ServiceTrigger::Manual)
    }

    pub fn stop(&self, registration_id: &str) -> Result<ServiceSnapshot, ServiceError> {
        let supervisor = self
            .existing_supervisor(registration_id)
            .ok_or_else(|| ServiceError::conflict("service is not running"))?;
        supervisor.stop().map_err(map_supervisor_error)
    }

    pub fn stop_with_reason(
        &self,
        registration_id: &str,
        reason: crate::runtime::process_supervisor::CancelReason,
    ) -> Result<ServiceSnapshot, ServiceError> {
        let supervisor = self
            .existing_supervisor(registration_id)
            .ok_or_else(|| ServiceError::conflict("service is not running"))?;
        supervisor
            .stop_with_reason(reason)
            .map_err(map_supervisor_error)
    }

    pub fn restart(&self, registration_id: &str) -> Result<ServiceSnapshot, ServiceError> {
        if self.is_shutting_down() {
            return Err(ServiceError::conflict("application is shutting down"));
        }
        let target = self.require_target(registration_id)?;
        let supervisor = self.supervisor_for(registration_id, &target.service_id);
        supervisor
            .restart(&supervisor_policy(&target.policy))
            .map_err(map_supervisor_error)
    }

    pub fn snapshot(&self, registration_id: &str) -> Result<Option<ServiceSnapshot>, ServiceError> {
        match self.existing_supervisor(registration_id) {
            Some(supervisor) => supervisor
                .snapshot()
                .map(Some)
                .map_err(map_supervisor_error),
            None => Ok(None),
        }
    }

    pub fn shutdown(&self) -> Result<(), ServiceError> {
        let supervisors = self
            .inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut first_error = None;
        for supervisor in supervisors {
            if let Err(error) = supervisor
                .stop_with_reason(crate::runtime::process_supervisor::CancelReason::Shutdown)
            {
                if first_error.is_none() {
                    first_error = Some(map_supervisor_error(error));
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn add_notification_listener(&self, listener: ServiceNotificationListener) -> u64 {
        let id = self
            .inner
            .ctx
            .next_listener_id
            .fetch_add(1, Ordering::SeqCst);
        self.inner
            .ctx
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((id, listener));
        id
    }

    pub fn remove_notification_listener(&self, id: u64) {
        self.inner
            .ctx
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(listener_id, _)| *listener_id != id);
    }

    pub fn database(&self) -> Arc<Database> {
        self.inner.ctx.db.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_test_event_hook(&self, hook: ServiceEventHook) {
        *self
            .inner
            .ctx
            .event_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }

    #[cfg(test)]
    pub(crate) fn set_test_persist_hook(&self, hook: ServicePersistHook) {
        *self
            .inner
            .ctx
            .persist_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }
}
