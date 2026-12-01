use std::{
    collections::HashMap,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

use crate::{
    compositor::{
        AcquireCommitId, AcquireWatchCancelReason, AcquireWatchRequest, ExplicitSyncPoint,
    },
    native::OutputEpochId,
    syncobj::{SyncobjEventfdErrnoClass, SyncobjEventfdError},
};

use super::event_loop::{NativeEventLoop, NativeEventSource, ReactorToken};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncobjEventfdCapability {
    Unknown,
    Supported,
    Unsupported,
    BrokenOrRejected(i32),
}

#[derive(Debug)]
struct FallbackEntry {
    deadline_ns: u64,
}

#[derive(Debug)]
struct FallbackSchedule {
    retry_interval_ns: u64,
    entries: HashMap<AcquireCommitId, FallbackEntry>,
}

pub trait AcquirePointNotifier {
    fn point_signaled(&self, point: &ExplicitSyncPoint) -> io::Result<bool>;
    fn register_eventfd(
        &self,
        point: &ExplicitSyncPoint,
        event_fd: BorrowedFd<'_>,
    ) -> Result<(), SyncobjEventfdError>;
}

#[derive(Debug, Default)]
pub struct DrmAcquirePointNotifier;

impl AcquirePointNotifier for DrmAcquirePointNotifier {
    fn point_signaled(&self, point: &ExplicitSyncPoint) -> io::Result<bool> {
        point.signaled_result()
    }

    fn register_eventfd(
        &self,
        point: &ExplicitSyncPoint,
        event_fd: BorrowedFd<'_>,
    ) -> Result<(), SyncobjEventfdError> {
        point.timeline.register_eventfd(point.point, event_fd)
    }
}

#[derive(Debug)]
struct AcquireWatch {
    token: ReactorToken,
    event_fd: OwnedFd,
    output_epoch: OutputEpochId,
    request: AcquireWatchRequest,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ExplicitSyncWatchMetrics {
    pub active_eventfd_watches: usize,
    pub active_fallback_watches: usize,
    pub registrations: u64,
    pub already_signaled: u64,
    pub eventfd_wakeups: u64,
    pub stale_wakeups: u64,
    pub duplicate_wakeups: u64,
    pub cancellations: u64,
    pub registration_failures: u64,
    pub fallback_activations: u64,
    pub maximum_simultaneous_watches: usize,
    pub leaked_watch_assertions: u64,
    pub last_registration_errno: i32,
    pub last_commit_to_ready_ns: u64,
    pub cancellations_by_reason: [u64; 9],
}

#[derive(Debug)]
pub enum AcquireRegistrationResult {
    AlreadyReady(AcquireWatchRequest),
    EventfdBacked(AcquireCommitId),
    FallbackBacked(AcquireCommitId),
}

#[derive(Debug)]
struct AcquireRegistrationFailure {
    error: io::Error,
    request: Option<AcquireWatchRequest>,
}

impl AcquireRegistrationFailure {
    fn with_request(error: io::Error, request: AcquireWatchRequest) -> Self {
        Self {
            error,
            request: Some(request),
        }
    }

    fn owned_by_registry(error: io::Error) -> Self {
        Self {
            error,
            request: None,
        }
    }
}

#[derive(Debug)]
pub struct AcquireRearmFailure {
    error: io::Error,
    parked: Vec<AcquireWatchRequest>,
}

impl AcquireRearmFailure {
    pub fn into_parts(self) -> (io::Error, Vec<AcquireWatchRequest>) {
        (self.error, self.parked)
    }
}

#[derive(Debug)]
pub enum AcquireReadyResult {
    Ready(AcquireWatchRequest),
    Pending,
    Stale,
    BackendMismatch(AcquireCommitId),
}

#[derive(Debug)]
pub struct ExplicitSyncWatchRegistry {
    watches_by_token: HashMap<ReactorToken, AcquireWatch>,
    watch_by_commit: HashMap<AcquireCommitId, ReactorToken>,
    fallback_requests: HashMap<AcquireCommitId, AcquireWatchRequest>,
    parked_requests: Vec<AcquireWatchRequest>,
    fallback_schedule: FallbackSchedule,
    capability: SyncobjEventfdCapability,
    // Generalized native-output ownership epoch. A synchronous output modeset
    // identifies the physical presentation pipeline that owns a watch, so a
    // wake from an earlier output epoch cannot re-enter the current output.
    output_epoch: OutputEpochId,
    metrics: ExplicitSyncWatchMetrics,
    recent_completed_tokens: std::collections::VecDeque<ReactorToken>,
}

impl ExplicitSyncWatchRegistry {
    pub fn new(refresh_interval_ns: u64, output_epoch: OutputEpochId) -> Self {
        Self {
            watches_by_token: HashMap::new(),
            watch_by_commit: HashMap::new(),
            fallback_requests: HashMap::new(),
            parked_requests: Vec::new(),
            fallback_schedule: FallbackSchedule::new(refresh_interval_ns),
            capability: SyncobjEventfdCapability::Unknown,
            output_epoch,
            metrics: ExplicitSyncWatchMetrics::default(),
            recent_completed_tokens: std::collections::VecDeque::new(),
        }
    }

    pub fn capability(&self) -> SyncobjEventfdCapability {
        self.capability
    }

    pub fn metrics(&self) -> ExplicitSyncWatchMetrics {
        let mut metrics = self.metrics;
        metrics.active_eventfd_watches = self.watches_by_token.len();
        metrics.active_fallback_watches = self.fallback_requests.len();
        metrics
    }

    pub fn has_fallback_requests(&self) -> bool {
        !self.fallback_requests.is_empty()
    }

    pub fn next_fallback_deadline_ns(&self) -> Option<u64> {
        self.fallback_schedule.next_deadline_ns()
    }

    pub fn set_output_epoch(&mut self, output_epoch: OutputEpochId) {
        // Callers must park every request before changing this epoch. Parked
        // requests are owned outside the registry and are explicitly rebound.
        debug_assert!(self.watches_by_token.is_empty());
        debug_assert!(self.fallback_requests.is_empty());
        debug_assert!(self.parked_requests.is_empty());
        self.output_epoch = output_epoch;
    }

    pub fn register<N: AcquirePointNotifier>(
        &mut self,
        request: AcquireWatchRequest,
        event_loop: &mut NativeEventLoop,
        now_ns: u64,
        notifier: &N,
    ) -> io::Result<AcquireRegistrationResult> {
        self.register_owned(request, event_loop, now_ns, notifier)
            .map_err(|failure| failure.error)
    }

    fn register_owned<N: AcquirePointNotifier>(
        &mut self,
        request: AcquireWatchRequest,
        event_loop: &mut NativeEventLoop,
        now_ns: u64,
        notifier: &N,
    ) -> Result<AcquireRegistrationResult, AcquireRegistrationFailure> {
        let request_for_error = request.clone();
        self.cancel_commit(
            request.commit_id,
            AcquireWatchCancelReason::Superseded,
            event_loop,
        )
        .map_err(|error| AcquireRegistrationFailure::with_request(error, request_for_error))?;
        if notifier
            .point_signaled(&request.acquire)
            .map_err(|error| AcquireRegistrationFailure::with_request(error, request.clone()))?
        {
            self.metrics.already_signaled = self.metrics.already_signaled.saturating_add(1);
            self.note_ready_latency(&request);
            return Ok(AcquireRegistrationResult::AlreadyReady(request));
        }
        if matches!(
            self.capability,
            SyncobjEventfdCapability::Unsupported | SyncobjEventfdCapability::BrokenOrRejected(_)
        ) {
            let id = request.commit_id;
            self.insert_fallback(request, now_ns);
            return Ok(AcquireRegistrationResult::FallbackBacked(id));
        }

        let event_fd = match create_event_fd() {
            Ok(event_fd) => event_fd,
            Err(error) => {
                self.metrics.registration_failures =
                    self.metrics.registration_failures.saturating_add(1);
                self.metrics.last_registration_errno = error.raw_os_error().unwrap_or(0);
                let id = request.commit_id;
                self.insert_fallback(request, now_ns);
                return Ok(AcquireRegistrationResult::FallbackBacked(id));
            }
        };
        if let Err(error) = notifier.register_eventfd(&request.acquire, event_fd.as_fd()) {
            self.metrics.registration_failures =
                self.metrics.registration_failures.saturating_add(1);
            self.metrics.last_registration_errno = error.raw_os_error().unwrap_or(0);
            match error.class() {
                SyncobjEventfdErrnoClass::Unsupported => {
                    self.capability = SyncobjEventfdCapability::Unsupported;
                    let id = request.commit_id;
                    self.insert_fallback(request, now_ns);
                    return Ok(AcquireRegistrationResult::FallbackBacked(id));
                }
                SyncobjEventfdErrnoClass::Failure(errno)
                    if errno != libc::EINVAL && errno != libc::EBADF =>
                {
                    self.capability = SyncobjEventfdCapability::BrokenOrRejected(errno);
                    let id = request.commit_id;
                    self.insert_fallback(request, now_ns);
                    return Ok(AcquireRegistrationResult::FallbackBacked(id));
                }
                SyncobjEventfdErrnoClass::Failure(_) => {
                    return Err(AcquireRegistrationFailure::with_request(
                        error.into_io_error(),
                        request,
                    ));
                }
            }
        }
        self.capability = SyncobjEventfdCapability::Supported;
        let token = match event_loop
            .register(event_fd.as_raw_fd(), NativeEventSource::ExplicitSyncAcquire)
        {
            Ok(token) => token,
            Err(error) => {
                self.metrics.registration_failures =
                    self.metrics.registration_failures.saturating_add(1);
                self.metrics.last_registration_errno = error.raw_os_error().unwrap_or(0);
                let id = request.commit_id;
                self.insert_fallback(request, now_ns);
                return Ok(AcquireRegistrationResult::FallbackBacked(id));
            }
        };
        let commit_id = request.commit_id;
        self.watch_by_commit.insert(commit_id, token);
        self.watches_by_token.insert(
            token,
            AcquireWatch {
                token,
                event_fd,
                output_epoch: self.output_epoch,
                request,
            },
        );
        self.metrics.registrations = self.metrics.registrations.saturating_add(1);
        self.update_maximum_watches();

        // The final check closes the pending-check/ioctl/epoll-add race. If it
        // misses a later signal, level-triggered eventfd readability remains
        // queued for the next epoll wait.
        let final_request = self
            .watches_by_token
            .get(&token)
            .map(|watch| watch.request.clone())
            .expect("new acquire watch must exist");
        let final_signaled = match notifier.point_signaled(&final_request.acquire) {
            Ok(signaled) => signaled,
            Err(error) => return Err(AcquireRegistrationFailure::owned_by_registry(error)),
        };
        if final_signaled {
            let request = match self.remove_eventfd_watch(token, event_loop) {
                Ok(Some(request)) => request,
                Ok(None) => {
                    return Err(AcquireRegistrationFailure::with_request(
                        io::Error::other(
                            "new acquire watch disappeared during final readiness check",
                        ),
                        final_request,
                    ));
                }
                Err(error) => return Err(AcquireRegistrationFailure::owned_by_registry(error)),
            };
            self.metrics.already_signaled = self.metrics.already_signaled.saturating_add(1);
            self.note_ready_latency(&request);
            return Ok(AcquireRegistrationResult::AlreadyReady(request));
        }
        Ok(AcquireRegistrationResult::EventfdBacked(commit_id))
    }

    pub fn rearm_parked_requests<N: AcquirePointNotifier>(
        &mut self,
        mut parked: Vec<AcquireWatchRequest>,
        event_loop: &mut NativeEventLoop,
        now_ns: u64,
        notifier: &N,
    ) -> Result<Vec<AcquireWatchRequest>, AcquireRearmFailure> {
        parked.append(&mut self.parked_requests);
        let mut already_ready = Vec::new();
        while !parked.is_empty() {
            let request = parked.remove(0);
            let registration = match self.register_owned(request, event_loop, now_ns, notifier) {
                Ok(registration) => registration,
                Err(failure) => {
                    let mut restored = match self.park_for_session_suspend(event_loop) {
                        Ok(registered) => registered,
                        Err(error) => {
                            // If the rollback itself cannot unregister a native watch, that
                            // watch remains owned by this registry. The failed request and the
                            // untouched suffix still remain recoverable in the parked queue.
                            let mut preserved = failure.request.into_iter().collect::<Vec<_>>();
                            preserved.append(&mut already_ready);
                            preserved.append(&mut parked);
                            return Err(AcquireRearmFailure {
                                error,
                                parked: preserved,
                            });
                        }
                    };
                    if let Some(request) = failure.request {
                        restored.push(request);
                    }
                    restored.append(&mut already_ready);
                    // Registry iteration is keyed by commit ID, so rollback order is not
                    // semantic; request identity and exactly-once ownership are the contract.
                    restored.append(&mut parked);
                    return Err(AcquireRearmFailure {
                        error: failure.error,
                        parked: restored,
                    });
                }
            };
            match registration {
                AcquireRegistrationResult::AlreadyReady(request) => already_ready.push(request),
                AcquireRegistrationResult::EventfdBacked(_)
                | AcquireRegistrationResult::FallbackBacked(_) => {}
            }
        }
        Ok(already_ready)
    }

    pub fn handle_ready<N: AcquirePointNotifier>(
        &mut self,
        token: ReactorToken,
        event_loop: &mut NativeEventLoop,
        output_epoch: OutputEpochId,
        notifier: &N,
    ) -> io::Result<AcquireReadyResult> {
        let Some(watch) = self.watches_by_token.get(&token) else {
            if self.recent_completed_tokens.contains(&token) {
                self.metrics.duplicate_wakeups = self.metrics.duplicate_wakeups.saturating_add(1);
            } else {
                self.metrics.stale_wakeups = self.metrics.stale_wakeups.saturating_add(1);
            }
            return Ok(AcquireReadyResult::Stale);
        };
        if watch.output_epoch != output_epoch {
            let commit_id = watch.request.commit_id;
            self.remove_eventfd_watch(token, event_loop)?;
            return Ok(AcquireReadyResult::BackendMismatch(commit_id));
        }
        match drain_event_fd(watch.event_fd.as_fd())? {
            EventFdDrain::Pending => return Ok(AcquireReadyResult::Pending),
            EventFdDrain::Ready(_) => {}
        }
        self.metrics.eventfd_wakeups = self.metrics.eventfd_wakeups.saturating_add(1);
        if !notifier.point_signaled(&watch.request.acquire)? {
            return Ok(AcquireReadyResult::Pending);
        }
        let request = self
            .remove_eventfd_watch(token, event_loop)?
            .ok_or_else(|| io::Error::other("ready acquire watch disappeared"))?;
        self.note_completed_token(token);
        self.note_ready_latency(&request);
        Ok(AcquireReadyResult::Ready(request))
    }

    pub fn retry_fallback<N: AcquirePointNotifier>(
        &mut self,
        now_ns: u64,
        notifier: &N,
    ) -> Vec<AcquireWatchRequest> {
        if self.fallback_requests.is_empty() {
            return Vec::new();
        }
        let due = self
            .fallback_requests
            .keys()
            .copied()
            .filter(|id| {
                self.fallback_schedule
                    .deadline_for(*id)
                    .is_some_and(|deadline| now_ns >= deadline)
            })
            .collect::<Vec<_>>();
        let mut ready = Vec::new();
        for id in due {
            let signaled = self
                .fallback_requests
                .get(&id)
                .is_some_and(|request| notifier.point_signaled(&request.acquire).unwrap_or(false));
            if signaled {
                self.fallback_schedule.remove(id);
                if let Some(request) = self.fallback_requests.remove(&id) {
                    self.note_ready_latency(&request);
                    ready.push(request);
                }
            } else {
                self.fallback_schedule.note_pending(id, now_ns);
            }
        }
        ready
    }

    pub fn cancel_commit(
        &mut self,
        commit_id: AcquireCommitId,
        reason: AcquireWatchCancelReason,
        event_loop: &mut NativeEventLoop,
    ) -> io::Result<bool> {
        let removed_eventfd = if let Some(token) = self.watch_by_commit.get(&commit_id).copied() {
            self.remove_eventfd_watch(token, event_loop)?.is_some()
        } else {
            false
        };
        let removed_fallback = self.fallback_requests.remove(&commit_id).is_some();
        self.fallback_schedule.remove(commit_id);
        if removed_eventfd || removed_fallback {
            self.metrics.cancellations = self.metrics.cancellations.saturating_add(1);
            self.metrics.cancellations_by_reason[cancellation_reason_index(reason)] =
                self.metrics.cancellations_by_reason[cancellation_reason_index(reason)]
                    .saturating_add(1);
        }
        Ok(removed_eventfd || removed_fallback)
    }

    pub fn shutdown(&mut self, event_loop: &mut NativeEventLoop) -> io::Result<()> {
        let tokens = self.watches_by_token.keys().copied().collect::<Vec<_>>();
        for token in tokens {
            self.remove_eventfd_watch(token, event_loop)?;
        }
        self.fallback_requests.clear();
        self.fallback_schedule.entries.clear();
        self.parked_requests.clear();
        if !self.watches_by_token.is_empty() || !self.watch_by_commit.is_empty() {
            self.metrics.leaked_watch_assertions =
                self.metrics.leaked_watch_assertions.saturating_add(1);
            return Err(io::Error::other(
                "explicit sync watch registry did not drain during shutdown",
            ));
        }
        Ok(())
    }

    pub fn park_for_session_suspend(
        &mut self,
        event_loop: &mut NativeEventLoop,
    ) -> io::Result<Vec<AcquireWatchRequest>> {
        let mut parked = std::mem::take(&mut self.parked_requests);
        let tokens = self.watches_by_token.keys().copied().collect::<Vec<_>>();
        for token in tokens {
            match self.remove_eventfd_watch(token, event_loop) {
                Ok(Some(request)) => parked.push(request),
                Ok(None) => {}
                Err(error) => {
                    // Keep requests already removed from the reactor inside the
                    // registry. Remaining watches still own their requests in
                    // `watches_by_token` and will be returned by a later park.
                    self.parked_requests = parked;
                    return Err(error);
                }
            }
        }
        parked.extend(self.fallback_requests.drain().map(|(_, request)| request));
        self.fallback_schedule.entries.clear();
        Ok(parked)
    }

    fn insert_fallback(&mut self, request: AcquireWatchRequest, now_ns: u64) {
        let commit_id = request.commit_id;
        self.fallback_requests.insert(commit_id, request);
        self.fallback_schedule.insert(commit_id, now_ns);
        self.metrics.fallback_activations = self.metrics.fallback_activations.saturating_add(1);
        self.update_maximum_watches();
    }

    fn remove_eventfd_watch(
        &mut self,
        token: ReactorToken,
        event_loop: &mut NativeEventLoop,
    ) -> io::Result<Option<AcquireWatchRequest>> {
        let Some(watch) = self.watches_by_token.get(&token) else {
            return Ok(None);
        };
        debug_assert_eq!(watch.token, token);
        event_loop.unregister(token)?;
        let watch = self
            .watches_by_token
            .remove(&token)
            .expect("acquire watch existed before epoll removal");
        self.watch_by_commit.remove(&watch.request.commit_id);
        Ok(Some(watch.request))
    }

    fn update_maximum_watches(&mut self) {
        self.metrics.maximum_simultaneous_watches = self
            .metrics
            .maximum_simultaneous_watches
            .max(self.watches_by_token.len() + self.fallback_requests.len());
    }

    fn note_completed_token(&mut self, token: ReactorToken) {
        const RECENT_TOKEN_LIMIT: usize = 256;
        if self.recent_completed_tokens.len() == RECENT_TOKEN_LIMIT {
            self.recent_completed_tokens.pop_front();
        }
        self.recent_completed_tokens.push_back(token);
    }

    fn note_ready_latency(&mut self, request: &AcquireWatchRequest) {
        self.metrics.last_commit_to_ready_ns =
            u64::try_from(request.received_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
    }
}

const fn cancellation_reason_index(reason: AcquireWatchCancelReason) -> usize {
    match reason {
        AcquireWatchCancelReason::Superseded => 0,
        AcquireWatchCancelReason::SurfaceDestroyed => 1,
        AcquireWatchCancelReason::BufferDestroyed => 2,
        AcquireWatchCancelReason::SyncSurfaceDestroyed => 3,
        AcquireWatchCancelReason::TimelineDestroyed => 4,
        AcquireWatchCancelReason::ClientDisconnected => 5,
        AcquireWatchCancelReason::BackendShutdown => 6,
        AcquireWatchCancelReason::Rejected => 7,
        AcquireWatchCancelReason::RoleDestroyed => 8,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventFdDrain {
    Pending,
    Ready(u64),
}

fn create_event_fd() -> io::Result<OwnedFd> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: eventfd returned a newly owned descriptor on success.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn drain_event_fd(event_fd: BorrowedFd<'_>) -> io::Result<EventFdDrain> {
    loop {
        let mut counter = 0u64;
        let read = unsafe {
            libc::read(
                event_fd.as_raw_fd(),
                (&mut counter as *mut u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if read == std::mem::size_of::<u64>() as isize {
            return Ok(EventFdDrain::Ready(counter));
        }
        if read < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() == io::ErrorKind::WouldBlock {
                return Ok(EventFdDrain::Pending);
            }
            return Err(error);
        }
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("eventfd read returned {read} bytes instead of 8"),
        ));
    }
}

impl FallbackSchedule {
    fn new(retry_interval_ns: u64) -> Self {
        Self {
            retry_interval_ns: retry_interval_ns.max(1),
            entries: HashMap::new(),
        }
    }

    fn insert(&mut self, commit_id: AcquireCommitId, now_ns: u64) {
        self.entries.insert(
            commit_id,
            FallbackEntry {
                deadline_ns: now_ns.saturating_add(self.retry_interval_ns),
            },
        );
    }

    fn remove(&mut self, commit_id: AcquireCommitId) -> bool {
        self.entries.remove(&commit_id).is_some()
    }

    fn next_deadline_ns(&self) -> Option<u64> {
        self.entries.values().map(|entry| entry.deadline_ns).min()
    }

    fn deadline_for(&self, commit_id: AcquireCommitId) -> Option<u64> {
        self.entries.get(&commit_id).map(|entry| entry.deadline_ns)
    }

    fn note_pending(&mut self, commit_id: AcquireCommitId, observed_ns: u64) {
        let Some(entry) = self.entries.get_mut(&commit_id) else {
            return;
        };
        if entry.deadline_ns <= observed_ns {
            // Preserve the original refresh phase, without iterating once
            // per missed refresh after suspend or a stalled GPU.
            let elapsed = observed_ns - entry.deadline_ns;
            let until_next = self.retry_interval_ns - elapsed % self.retry_interval_ns;
            entry.deadline_ns = observed_ns.saturating_add(until_next);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, time::Instant};

    use super::*;

    struct FakeNotifier {
        signaled: Cell<bool>,
        signal_during_registration: bool,
        registration_errno: Option<i32>,
        registration_calls: Cell<usize>,
        fail_registration_on: Option<usize>,
    }

    impl FakeNotifier {
        fn pending() -> Self {
            Self {
                signaled: Cell::new(false),
                signal_during_registration: false,
                registration_errno: None,
                registration_calls: Cell::new(0),
                fail_registration_on: None,
            }
        }

        fn failing_on_registration(number: usize) -> Self {
            Self {
                fail_registration_on: Some(number),
                ..Self::pending()
            }
        }
    }

    impl AcquirePointNotifier for FakeNotifier {
        fn point_signaled(&self, _point: &ExplicitSyncPoint) -> io::Result<bool> {
            Ok(self.signaled.get())
        }

        fn register_eventfd(
            &self,
            _point: &ExplicitSyncPoint,
            _event_fd: BorrowedFd<'_>,
        ) -> Result<(), SyncobjEventfdError> {
            let registration = self.registration_calls.get() + 1;
            self.registration_calls.set(registration);
            if self.fail_registration_on == Some(registration) {
                return Err(SyncobjEventfdError::from_errno(libc::EINVAL));
            }
            if let Some(errno) = self.registration_errno {
                return Err(SyncobjEventfdError::from_errno(errno));
            }
            if self.signal_during_registration {
                self.signaled.set(true);
            }
            Ok(())
        }
    }

    struct ReadyThenFailNotifier {
        point_calls: Cell<usize>,
        registration_calls: Cell<usize>,
    }

    impl AcquirePointNotifier for ReadyThenFailNotifier {
        fn point_signaled(&self, _point: &ExplicitSyncPoint) -> io::Result<bool> {
            let call = self.point_calls.get() + 1;
            self.point_calls.set(call);
            Ok(call == 2)
        }

        fn register_eventfd(
            &self,
            _point: &ExplicitSyncPoint,
            _event_fd: BorrowedFd<'_>,
        ) -> Result<(), SyncobjEventfdError> {
            let call = self.registration_calls.get() + 1;
            self.registration_calls.set(call);
            if call == 2 {
                Err(SyncobjEventfdError::from_errno(libc::EINVAL))
            } else {
                Ok(())
            }
        }
    }

    fn request(id: u64, surface_id: u32) -> AcquireWatchRequest {
        AcquireWatchRequest {
            commit_id: AcquireCommitId::for_tests(id),
            surface_id,
            buffer_id: id as u32 + 100,
            acquire: ExplicitSyncPoint::for_tests(id as u32, id + 10),
            received_at: Instant::now(),
        }
    }

    fn signal_counter(fd: BorrowedFd<'_>, value: u64) {
        let written = unsafe {
            libc::write(
                fd.as_raw_fd(),
                (&value as *const u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        assert_eq!(written, std::mem::size_of::<u64>() as isize);
    }

    #[test]
    fn fallback_deadline_exists_only_while_fallback_watches_exist() {
        let mut fallback = FallbackSchedule::new(16_666_666);

        assert_eq!(fallback.next_deadline_ns(), None);
        fallback.insert(AcquireCommitId::for_tests(1), 100);
        assert_eq!(fallback.next_deadline_ns(), Some(16_666_766));
        assert!(fallback.remove(AcquireCommitId::for_tests(1)));
        assert_eq!(fallback.next_deadline_ns(), None);
    }

    #[test]
    fn fallback_deadlines_advance_absolutely_without_drift() {
        let mut fallback = FallbackSchedule::new(10);
        let id = AcquireCommitId::for_tests(1);
        fallback.insert(id, 100);

        fallback.note_pending(id, 145);

        assert_eq!(fallback.deadline_for(id), Some(150));
        fallback.note_pending(id, 1_000_000_000_005);
        assert_eq!(fallback.deadline_for(id), Some(1_000_000_000_010));
        fallback.note_pending(id, u64::MAX);
        assert_eq!(fallback.deadline_for(id), Some(u64::MAX));
    }

    #[test]
    fn capability_distinguishes_supported_unsupported_and_broken() {
        assert_ne!(
            SyncobjEventfdCapability::Supported,
            SyncobjEventfdCapability::Unsupported
        );
        assert_eq!(
            SyncobjEventfdCapability::BrokenOrRejected(libc::EINVAL),
            SyncobjEventfdCapability::BrokenOrRejected(libc::EINVAL)
        );
    }

    #[test]
    fn eventfd_wakeup_completes_exact_watch_once() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());
        let registration = registry
            .register(request(1, 20), &mut event_loop, 100, &notifier)
            .unwrap();
        let AcquireRegistrationResult::EventfdBacked(commit_id) = registration else {
            panic!("expected eventfd-backed registration");
        };
        let token = registry.watch_by_commit[&commit_id];
        let watch = &registry.watches_by_token[&token];
        signal_counter(watch.event_fd.as_fd(), 3);
        notifier.signaled.set(true);

        let wakeup = event_loop.wait().unwrap();
        assert_eq!(wakeup.explicit_sync_acquire_tokens, vec![token]);
        let result = registry
            .handle_ready(token, &mut event_loop, OutputEpochId::initial(), &notifier)
            .unwrap();
        let AcquireReadyResult::Ready(ready) = result else {
            panic!("expected exact ready result");
        };
        assert_eq!(ready.commit_id, commit_id);
        assert!(matches!(
            registry
                .handle_ready(token, &mut event_loop, OutputEpochId::initial(), &notifier)
                .unwrap(),
            AcquireReadyResult::Stale
        ));
        assert_eq!(registry.metrics().active_eventfd_watches, 0);
    }

    #[test]
    fn signal_during_registration_uses_fast_path_without_retained_watch() {
        let notifier = FakeNotifier {
            signaled: Cell::new(false),
            signal_during_registration: true,
            registration_errno: None,
            registration_calls: Cell::new(0),
            fail_registration_on: None,
        };
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());

        let result = registry
            .register(request(1, 20), &mut event_loop, 100, &notifier)
            .unwrap();

        assert!(matches!(result, AcquireRegistrationResult::AlreadyReady(_)));
        assert_eq!(registry.metrics().active_eventfd_watches, 0);
        assert_eq!(registry.metrics().already_signaled, 1);
    }

    #[test]
    fn unsupported_ioctl_activates_only_bounded_fallback() {
        let notifier = FakeNotifier {
            signaled: Cell::new(false),
            signal_during_registration: false,
            registration_errno: Some(libc::ENOTTY),
            registration_calls: Cell::new(0),
            fail_registration_on: None,
        };
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());

        assert!(matches!(
            registry
                .register(request(1, 20), &mut event_loop, 100, &notifier)
                .unwrap(),
            AcquireRegistrationResult::FallbackBacked(_)
        ));
        assert_eq!(registry.capability(), SyncobjEventfdCapability::Unsupported);
        assert_eq!(registry.next_fallback_deadline_ns(), Some(110));
        assert!(registry.retry_fallback(109, &notifier).is_empty());
        notifier.signaled.set(true);
        assert_eq!(registry.retry_fallback(110, &notifier).len(), 1);
        assert_eq!(registry.next_fallback_deadline_ns(), None);
    }

    #[test]
    fn canceled_watch_turns_already_returned_token_stale() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());
        let AcquireRegistrationResult::EventfdBacked(id) = registry
            .register(request(1, 20), &mut event_loop, 100, &notifier)
            .unwrap()
        else {
            panic!("expected eventfd watch");
        };
        let token = registry.watch_by_commit[&id];

        assert!(
            registry
                .cancel_commit(id, AcquireWatchCancelReason::Superseded, &mut event_loop)
                .unwrap()
        );
        assert!(matches!(
            registry
                .handle_ready(token, &mut event_loop, OutputEpochId::initial(), &notifier)
                .unwrap(),
            AcquireReadyResult::Stale
        ));
    }

    #[test]
    fn defensive_check_keeps_watch_when_counter_wakes_before_point_is_signaled() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());
        let AcquireRegistrationResult::EventfdBacked(id) = registry
            .register(request(1, 20), &mut event_loop, 100, &notifier)
            .unwrap()
        else {
            panic!("expected eventfd watch");
        };
        let token = registry.watch_by_commit[&id];
        signal_counter(registry.watches_by_token[&token].event_fd.as_fd(), 1);

        assert!(matches!(
            registry
                .handle_ready(token, &mut event_loop, OutputEpochId::initial(), &notifier)
                .unwrap(),
            AcquireReadyResult::Pending
        ));
        assert_eq!(registry.metrics().active_eventfd_watches, 1);
    }

    #[test]
    fn backend_generation_mismatch_cancels_without_readiness() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());
        let AcquireRegistrationResult::EventfdBacked(id) = registry
            .register(request(1, 20), &mut event_loop, 100, &notifier)
            .unwrap()
        else {
            panic!("expected eventfd watch");
        };
        let token = registry.watch_by_commit[&id];

        assert!(matches!(
            registry
                .handle_ready(token, &mut event_loop, OutputEpochId::new(2).unwrap(), &notifier)
                .unwrap(),
            AcquireReadyResult::BackendMismatch(mismatch) if mismatch == id
        ));
        assert_eq!(registry.metrics().active_eventfd_watches, 0);
    }

    #[test]
    fn shutdown_removes_all_eventfd_and_fallback_watches() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());
        registry
            .register(request(1, 20), &mut event_loop, 100, &notifier)
            .unwrap();
        registry.capability = SyncobjEventfdCapability::Unsupported;
        registry
            .register(request(2, 21), &mut event_loop, 100, &notifier)
            .unwrap();

        registry.shutdown(&mut event_loop).unwrap();

        let metrics = registry.metrics();
        assert_eq!(metrics.active_eventfd_watches, 0);
        assert_eq!(metrics.active_fallback_watches, 0);
        assert_eq!(registry.next_fallback_deadline_ns(), None);
        assert_eq!(metrics.leaked_watch_assertions, 0);
    }

    #[test]
    fn park_for_session_suspend_returns_every_removed_request() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());
        registry
            .register(request(1, 20), &mut event_loop, 100, &notifier)
            .unwrap();
        registry.capability = SyncobjEventfdCapability::Unsupported;
        registry
            .register(request(2, 21), &mut event_loop, 100, &notifier)
            .unwrap();

        let parked = registry.park_for_session_suspend(&mut event_loop).unwrap();

        assert_eq!(parked.len(), 2);
        assert_eq!(registry.metrics().active_eventfd_watches, 0);
        assert_eq!(registry.metrics().active_fallback_watches, 0);
    }

    #[test]
    fn parked_watch_rearms_in_new_generation_and_old_token_stays_stale() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());
        let AcquireRegistrationResult::EventfdBacked(id) = registry
            .register(request(1, 20), &mut event_loop, 100, &notifier)
            .unwrap()
        else {
            panic!("expected eventfd watch");
        };
        let old_token = registry.watch_by_commit[&id];
        let parked = registry.park_for_session_suspend(&mut event_loop).unwrap();
        registry.set_output_epoch(OutputEpochId::new(2).unwrap());
        registry
            .register(
                parked.into_iter().next().unwrap(),
                &mut event_loop,
                200,
                &notifier,
            )
            .unwrap();

        assert!(matches!(
            registry
                .handle_ready(
                    old_token,
                    &mut event_loop,
                    OutputEpochId::new(2).unwrap(),
                    &notifier
                )
                .unwrap(),
            AcquireReadyResult::Stale
        ));
        assert_eq!(registry.watches_by_token.len(), 1);
        assert_eq!(
            registry
                .watches_by_token
                .values()
                .next()
                .unwrap()
                .output_epoch,
            OutputEpochId::new(2).unwrap()
        );
    }

    #[test]
    fn permanently_unsignaled_watch_is_parked_and_rearmed_for_output_generation() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());
        let request = request(31, 41);
        let AcquireRegistrationResult::EventfdBacked(commit_id) = registry
            .register(request.clone(), &mut event_loop, 100, &notifier)
            .unwrap()
        else {
            panic!("expected a pending eventfd watch");
        };

        let parked = registry.park_for_session_suspend(&mut event_loop).unwrap();
        registry.set_output_epoch(OutputEpochId::new(2).unwrap());
        let ready = registry
            .rearm_parked_requests(parked, &mut event_loop, 200, &notifier)
            .expect("an unsignaled fence remains a valid pending obligation");

        assert!(ready.is_empty());
        assert_eq!(registry.output_epoch, OutputEpochId::new(2).unwrap());
        assert_eq!(registry.metrics().active_eventfd_watches, 1);
        let rebound = &registry.watches_by_token[&registry.watch_by_commit[&commit_id]].request;
        assert_eq!(rebound.commit_id, request.commit_id);
        assert_eq!(rebound.surface_id, request.surface_id);
    }

    fn request_ids(requests: &[AcquireWatchRequest]) -> Vec<u64> {
        let mut ids = requests
            .iter()
            .map(|request| request.commit_id.get())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    fn parked_requests(count: u64) -> Vec<AcquireWatchRequest> {
        (1..=count).map(|id| request(id, 20 + id as u32)).collect()
    }

    #[test]
    fn parked_rearm_failure_on_first_request_preserves_every_request() {
        let notifier = FakeNotifier::failing_on_registration(1);
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());

        let failure = registry
            .rearm_parked_requests(parked_requests(3), &mut event_loop, 100, &notifier)
            .expect_err("first registration should fail");

        assert_eq!(registry.metrics().active_eventfd_watches, 0);
        assert_eq!(registry.metrics().active_fallback_watches, 0);
        let (_, parked) = failure.into_parts();
        assert_eq!(request_ids(&parked), vec![1, 2, 3]);
    }

    #[test]
    fn parked_rearm_failure_in_middle_rolls_back_registered_requests_and_suffix() {
        let notifier = FakeNotifier::failing_on_registration(3);
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());

        let failure = registry
            .rearm_parked_requests(parked_requests(5), &mut event_loop, 100, &notifier)
            .expect_err("third registration should fail");

        assert_eq!(registry.metrics().active_eventfd_watches, 0);
        assert_eq!(registry.metrics().active_fallback_watches, 0);
        let (_, parked) = failure.into_parts();
        assert_eq!(request_ids(&parked), vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn parked_rearm_failure_restores_provisional_ready_requests() {
        let notifier = ReadyThenFailNotifier {
            point_calls: Cell::new(0),
            registration_calls: Cell::new(0),
        };
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());

        let failure = registry
            .rearm_parked_requests(parked_requests(3), &mut event_loop, 100, &notifier)
            .expect_err("second registration should fail after the first is ready");

        let (_, parked) = failure.into_parts();
        assert_eq!(registry.metrics().active_eventfd_watches, 0);
        assert_eq!(registry.metrics().active_fallback_watches, 0);
        assert_eq!(request_ids(&parked), vec![1, 2, 3]);
    }

    #[test]
    fn parked_rearm_failure_on_final_request_preserves_all_requests() {
        let notifier = FakeNotifier::failing_on_registration(3);
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());

        let failure = registry
            .rearm_parked_requests(parked_requests(3), &mut event_loop, 100, &notifier)
            .expect_err("final registration should fail");

        assert_eq!(registry.metrics().active_eventfd_watches, 0);
        assert_eq!(registry.metrics().active_fallback_watches, 0);
        let (_, parked) = failure.into_parts();
        assert_eq!(request_ids(&parked), vec![1, 2, 3]);
    }

    #[test]
    fn parked_rearm_full_success_activates_each_request_once() {
        let notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());

        let already_ready = registry
            .rearm_parked_requests(parked_requests(3), &mut event_loop, 100, &notifier)
            .expect("all registrations should succeed");

        assert!(already_ready.is_empty());
        assert_eq!(registry.metrics().active_eventfd_watches, 3);
        assert_eq!(registry.metrics().active_fallback_watches, 0);
        assert_eq!(
            request_ids(
                &registry
                    .watches_by_token
                    .values()
                    .map(|watch| watch.request.clone())
                    .collect::<Vec<_>>()
            ),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn failed_rearm_can_be_retried_in_the_current_generation_without_duplicates() {
        let initial_notifier = FakeNotifier::pending();
        let failing_notifier = FakeNotifier::failing_on_registration(2);
        let success_notifier = FakeNotifier::pending();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let mut registry = ExplicitSyncWatchRegistry::new(10, OutputEpochId::initial());

        let AcquireRegistrationResult::EventfdBacked(old_commit_id) = registry
            .register(request(99, 119), &mut event_loop, 100, &initial_notifier)
            .unwrap()
        else {
            panic!("expected old-generation eventfd watch");
        };
        let old_token = registry.watch_by_commit[&old_commit_id];
        let mut parked = registry.park_for_session_suspend(&mut event_loop).unwrap();
        registry.set_output_epoch(OutputEpochId::new(2).unwrap());
        parked.extend(parked_requests(3));

        let failure = registry
            .rearm_parked_requests(parked, &mut event_loop, 100, &failing_notifier)
            .expect_err("second registration should fail");
        let (_, parked) = failure.into_parts();
        let already_ready = registry
            .rearm_parked_requests(parked, &mut event_loop, 200, &success_notifier)
            .expect("preserved requests should rearm later");

        assert!(already_ready.is_empty());
        assert_eq!(registry.output_epoch, OutputEpochId::new(2).unwrap());
        assert_eq!(registry.metrics().active_eventfd_watches, 4);
        assert_eq!(registry.metrics().active_fallback_watches, 0);
        assert!(matches!(
            registry
                .handle_ready(
                    old_token,
                    &mut event_loop,
                    OutputEpochId::new(2).unwrap(),
                    &success_notifier
                )
                .unwrap(),
            AcquireReadyResult::Stale
        ));
    }
}
