use std::time::{Duration, Instant};

const WARM_BYTES: usize = 256 * 1024;
const LARGE_BYTES: usize = 1024 * 1024;
const IDLE_DELAY: Duration = Duration::from_secs(10);

/// Reusable CPU conversion storage shared by every ordinary texture upload.
#[derive(Default)]
pub(super) struct UploadScratch {
    pub(super) rgba: Vec<u8>,
    trim_deadline: Option<Instant>,
}

impl UploadScratch {
    pub(super) fn note_conversion(&mut self, now: Instant) {
        if self.rgba.len() > WARM_BYTES && self.rgba.capacity() > LARGE_BYTES {
            self.trim_deadline = Some(now + IDLE_DELAY);
        } else if self.rgba.capacity() > LARGE_BYTES && self.trim_deadline.is_none() {
            self.trim_deadline = Some(now + IDLE_DELAY);
        }
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.trim_deadline
    }

    pub(super) fn maintain(&mut self, now: Instant) {
        if self.trim_deadline.is_some_and(|deadline| deadline <= now) {
            self.trim_deadline = None;
            // The GL upload has consumed these bytes before returning.
            self.rgba.clear();
            self.rgba.shrink_to(WARM_BYTES);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_conversion_storage_trims_after_idle_but_small_uploads_do_not_extend_it() {
        let mut scratch = UploadScratch::default();
        let now = Instant::now();
        scratch.rgba.resize(8 * 1024 * 1024, 0);
        scratch.note_conversion(now);
        scratch.maintain(now + Duration::from_secs(9));
        assert!(scratch.rgba.capacity() >= 8 * 1024 * 1024);
        scratch.rgba.resize(128, 0);
        scratch.note_conversion(now + Duration::from_secs(9));
        scratch.maintain(now + IDLE_DELAY);
        assert!(scratch.rgba.capacity() <= WARM_BYTES);
        assert_eq!(scratch.next_deadline(), None);
    }

    #[test]
    fn repeated_large_upload_keeps_storage_warm() {
        let mut scratch = UploadScratch::default();
        let now = Instant::now();
        scratch.rgba.resize(2 * 1024 * 1024, 0);
        scratch.note_conversion(now);
        scratch.note_conversion(now + Duration::from_secs(9));
        scratch.maintain(now + IDLE_DELAY);
        assert!(scratch.rgba.capacity() >= 2 * 1024 * 1024);
        scratch.maintain(now + Duration::from_secs(19));
        assert!(scratch.rgba.capacity() <= WARM_BYTES);
    }
}
