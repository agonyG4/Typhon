//! ext-idle-notify-v1.
//!
//! Every notification object carries its own timer, restarted on user
//! activity (the same input feed as the compositor idle authority). Objects
//! from `get_idle_notification` never go idle while an effective idle
//! inhibitor exists; `get_input_idle_notification` (v2) objects ignore
//! inhibitors. Timers are serviced from the compositor tick and from the
//! native wake plan, which wakes at the earliest pending deadline.

use std::time::{Duration, Instant};

use wayland_protocols::ext::idle_notify::v1::server::{
    ext_idle_notification_v1, ext_idle_notifier_v1,
};

use super::*;

#[derive(Debug)]
struct IdleNotification {
    resource: ext_idle_notification_v1::ExtIdleNotificationV1,
    timeout: Duration,
    respects_inhibitors: bool,
    armed_at: Instant,
    idle: bool,
}

impl IdleNotification {
    fn counts_down(&self, inhibited: bool) -> bool {
        !self.idle && !(self.respects_inhibitors && inhibited)
    }

    fn deadline(&self) -> Instant {
        self.armed_at + self.timeout
    }

    fn resume(&mut self, now: Instant) -> bool {
        self.armed_at = now;
        if !self.idle {
            return false;
        }
        self.idle = false;
        self.resource
            .send_event(ext_idle_notification_v1::Event::Resumed)
            .is_ok()
    }
}

#[derive(Debug, Default)]
pub(super) struct IdleNotifyState {
    notifications: Vec<IdleNotification>,
    inhibited: bool,
}

impl IdleNotifyState {
    fn add(
        &mut self,
        resource: ext_idle_notification_v1::ExtIdleNotificationV1,
        timeout_ms: u32,
        respects_inhibitors: bool,
        now: Instant,
    ) {
        self.notifications.push(IdleNotification {
            resource,
            timeout: Duration::from_millis(u64::from(timeout_ms)),
            respects_inhibitors,
            armed_at: now,
            idle: false,
        });
    }

    fn remove(&mut self, resource: &ext_idle_notification_v1::ExtIdleNotificationV1) {
        self.notifications
            .retain(|notification| notification.resource.id() != resource.id());
    }

    pub(super) fn is_empty(&self) -> bool {
        self.notifications.is_empty()
    }

    /// User activity: restarts every timer and resumes idle objects.
    /// Returns whether any event was sent.
    pub(super) fn note_activity(&mut self, now: Instant) -> bool {
        let mut sent = false;
        for notification in &mut self.notifications {
            sent |= notification.resume(now);
        }
        sent
    }

    /// An inhibitor appearing resumes inhibitor-respecting objects; one going
    /// away restarts their timers so the timeout counts from that moment.
    pub(super) fn note_inhibited(&mut self, inhibited: bool, now: Instant) -> bool {
        if inhibited == self.inhibited {
            return false;
        }
        self.inhibited = inhibited;
        let mut sent = false;
        for notification in self
            .notifications
            .iter_mut()
            .filter(|notification| notification.respects_inhibitors)
        {
            sent |= notification.resume(now);
        }
        sent
    }

    /// Sends `idled` for every expired timer. Returns whether anything was
    /// sent and the next deadline.
    pub(super) fn service(&mut self, now: Instant) -> (bool, Option<Instant>) {
        let inhibited = self.inhibited;
        let mut sent = false;
        let mut next: Option<Instant> = None;
        for notification in &mut self.notifications {
            if !notification.counts_down(inhibited) {
                continue;
            }
            let deadline = notification.deadline();
            if deadline <= now {
                notification.idle = true;
                sent |= notification
                    .resource
                    .send_event(ext_idle_notification_v1::Event::Idled)
                    .is_ok();
            } else {
                next = Some(next.map_or(deadline, |next| next.min(deadline)));
            }
        }
        (sent, next)
    }
}

impl CompositorState {
    /// Sends due `idled` events; returns whether any was sent and the next
    /// timer deadline.
    pub(super) fn service_idle_notifications(&mut self, now: Instant) -> (bool, Option<Instant>) {
        if self.idle_notify.is_empty() {
            return (false, None);
        }
        // Inhibitor effectiveness follows visibility, which changes without
        // an inhibitor request.
        self.reconcile_idle_inhibition();
        self.idle_notify.service(now)
    }
}

pub(super) fn register_idle_notifier_global(display: &DisplayHandle) {
    display.create_global::<CompositorState, ext_idle_notifier_v1::ExtIdleNotifierV1, _>(
        protocols::versions::EXT_IDLE_NOTIFIER_V1,
        (),
    );
}

impl GlobalDispatch<ext_idle_notifier_v1::ExtIdleNotifierV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ext_idle_notifier_v1::ExtIdleNotifierV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ext_idle_notifier_v1::ExtIdleNotifierV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ext_idle_notifier_v1::ExtIdleNotifierV1,
        request: ext_idle_notifier_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (id, timeout, respects_inhibitors) = match request {
            ext_idle_notifier_v1::Request::GetIdleNotification {
                id,
                timeout,
                seat: _,
            } => (id, timeout, true),
            ext_idle_notifier_v1::Request::GetInputIdleNotification {
                id,
                timeout,
                seat: _,
            } => (id, timeout, false),
            ext_idle_notifier_v1::Request::Destroy => return,
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "ext_idle_notifier_v1",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
                return;
            }
        };
        let notification = data_init.init(id, ());
        let now = Instant::now();
        state.reconcile_idle_inhibition();
        state
            .idle_notify
            .add(notification, timeout, respects_inhibitors, now);
    }
}

impl Dispatch<ext_idle_notification_v1::ExtIdleNotificationV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ext_idle_notification_v1::ExtIdleNotificationV1,
        request: ext_idle_notification_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_idle_notification_v1::Request::Destroy = request {
            state.idle_notify.remove(resource);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ext_idle_notification_v1::ExtIdleNotificationV1,
        _data: &(),
    ) {
        state.idle_notify.remove(resource);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inhibitor_transition_is_idempotent() {
        let mut state = IdleNotifyState::default();
        let now = Instant::now();
        assert!(!state.note_inhibited(false, now));
        assert!(!state.note_inhibited(true, now));
        assert!(state.inhibited);
        assert!(!state.note_inhibited(true, now));
    }
}
