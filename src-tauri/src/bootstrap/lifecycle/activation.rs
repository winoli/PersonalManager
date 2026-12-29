//! Activation forwarding, navigation state updates and listener fan-out.

use crate::platform::windows::notifications::{NavigationTarget, NotificationActivation};

use super::{Lifecycle, LifecycleInner, NavigationListener};

impl Lifecycle {
    pub(super) fn navigate_to(&self, activation: NotificationActivation) -> NavigationTarget {
        let target: NavigationTarget = activation.into();
        let listeners = {
            let mut state = self
                .inner
                .navigation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.last = Some(target.clone());
            state
                .listeners
                .iter()
                .map(|(_, listener)| listener.clone())
                .collect::<Vec<_>>()
        };
        for listener in listeners {
            listener(&target);
        }
        target
    }

    pub fn handle_activation_argument(&self, argument: &str) -> Option<NavigationTarget> {
        let activation = NotificationActivation::from_argument(argument)?;
        Some(self.navigate_to(activation))
    }

    pub fn last_navigation(&self) -> Option<NavigationTarget> {
        self.inner
            .navigation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last
            .clone()
    }

    pub fn add_navigation_listener(&self, listener: NavigationListener) -> u64 {
        let mut state = self
            .inner
            .navigation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = state.next_listener_id;
        state.next_listener_id += 1;
        state.listeners.push((id, listener));
        id
    }

    pub fn remove_navigation_listener(&self, id: u64) {
        let mut state = self
            .inner
            .navigation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .listeners
            .retain(|(listener_id, _)| *listener_id != id);
    }

    pub fn poll_activations(&self) -> Vec<NavigationTarget> {
        let forwarded = self.inner.single_instance.take_forwarded_activations();
        let mut targets = Vec::new();
        for argument in forwarded {
            if let Some(target) = self.handle_activation_argument(&argument) {
                targets.push(target);
            }
        }
        targets
    }
}

impl LifecycleInner {
    pub(super) fn poll_activations(&self) -> Vec<NavigationTarget> {
        let forwarded = self.single_instance.take_forwarded_activations();
        let mut targets = Vec::new();
        for argument in forwarded {
            if let Some(activation) = NotificationActivation::from_argument(&argument) {
                let target: NavigationTarget = activation.into();
                let listeners = {
                    let mut state = self
                        .navigation
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.last = Some(target.clone());
                    state
                        .listeners
                        .iter()
                        .map(|(_, listener)| listener.clone())
                        .collect::<Vec<_>>()
                };
                for listener in listeners {
                    listener(&target);
                }
                targets.push(target);
            }
        }
        targets
    }
}
