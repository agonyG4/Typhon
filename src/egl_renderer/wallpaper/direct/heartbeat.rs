//! Optional negotiated control-plane heartbeat. A quiet scene is not a
//! hung scene. The extension uses existing SettingChanged/ReportState
//! messages and does not require a frame or allocate a GPU buffer.
use std::{
    io,
    time::{Duration, Instant},
};
pub(super) const ENABLE: &str = "astrea.host.heartbeat";
pub(super) const CAPABILITY: &str = "astrea.heartbeat.capability";
pub(super) const PROBE: &str = "astrea.heartbeat.probe";
pub(super) const REPLY: &str = "astrea.heartbeat.reply";
const INTERVAL: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Heartbeat {
    supported: bool,
    hidden: bool,
    next: Option<Instant>,
    pending: Option<u64>,
    nonce: u64,
}
impl Heartbeat {
    #[cfg(test)]
    pub(super) fn qualification_state(&self) -> (bool, u64, bool) {
        (self.supported, self.nonce, self.pending.is_some())
    }

    pub fn visibility(&mut self, hidden: bool, now: Instant) {
        if self.hidden == hidden {
            return;
        }
        self.hidden = hidden;
        self.pending = None;
        self.next = (self.supported && !hidden).then_some(now);
    }
    pub fn observe(&mut self, tags: &[(String, String)], now: Instant) {
        for (k, v) in tags {
            if k == CAPABILITY && v == "1" && !self.supported {
                self.supported = true;
                if !self.hidden {
                    self.next = Some(now + INTERVAL);
                }
            } else if k == REPLY && self.pending.is_some_and(|n| v.parse::<u64>() == Ok(n)) {
                self.pending = None;
                self.next = (!self.hidden).then_some(now + INTERVAL);
            }
        }
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }
    pub fn probe(&mut self, now: Instant) -> io::Result<Option<u64>> {
        if self.next.is_none_or(|d| d > now) {
            return Ok(None);
        }
        if self.pending.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "wallpaper renderer heartbeat timed out",
            ));
        }
        self.nonce = self
            .nonce
            .checked_add(1)
            .ok_or_else(|| io::Error::other("heartbeat nonce overflow"))?;
        self.pending = Some(self.nonce);
        self.next = Some(now + TIMEOUT);
        Ok(self.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_peer_does_not_get_false_timeout() {
        let mut h = Heartbeat::default();
        assert!(
            h.probe(Instant::now() + Duration::from_secs(100))
                .unwrap()
                .is_none()
        );
        assert!(h.deadline().is_none());
    }
    #[test]
    fn negotiated_static_peer_and_stale_reply() {
        let now = Instant::now();
        let mut h = Heartbeat::default();
        h.observe(&[(CAPABILITY.into(), "1".into())], now);
        let n = h.probe(now + INTERVAL).unwrap().unwrap();
        h.observe(&[(REPLY.into(), (n + 1).to_string())], now + INTERVAL);
        assert_eq!(h.deadline(), Some(now + INTERVAL + TIMEOUT));
        h.observe(&[(REPLY.into(), n.to_string())], now + INTERVAL);
        assert_eq!(h.deadline(), Some(now + INTERVAL + INTERVAL));
        h.probe(now + INTERVAL + INTERVAL).unwrap().unwrap();
        assert_eq!(
            h.probe(now + INTERVAL + INTERVAL + TIMEOUT)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
    }
    #[test]
    fn hidden_peer_suspends_probe_and_resume_uses_new_nonce() {
        let now = Instant::now();
        let mut h = Heartbeat::default();
        h.observe(&[(CAPABILITY.into(), "1".into())], now);
        let n = h.probe(now + INTERVAL).unwrap().unwrap();
        h.visibility(true, now + INTERVAL);
        assert!(h.deadline().is_none());
        h.visibility(false, now + INTERVAL + TIMEOUT);
        let m = h.probe(now + INTERVAL + TIMEOUT).unwrap().unwrap();
        assert!(m > n);
        h.observe(&[(REPLY.into(), n.to_string())], now + INTERVAL + TIMEOUT);
        assert!(h.pending.is_some());
    }
}
