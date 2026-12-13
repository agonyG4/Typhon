//! A bounded compositor-owned, non-security startup visual.
use std::time::{Duration,Instant};
const WAIT:Duration=Duration::from_millis(350);
const FADE:Duration=Duration::from_millis(160);
const STEP:Duration=Duration::from_millis(16);
const ZOOM_WAIT:Duration=Duration::from_millis(1800);
const ZOOM_DURATION:Duration=Duration::from_millis(300);
const ZOOM_STEP:Duration=Duration::from_millis(8);
const ZOOM_START:u16=1035;
#[derive(Debug,Default)]
pub(super) struct LoginReveal{
    waiting_until:Option<Instant>,
    started_at:Option<Instant>,
    next:Option<Instant>,
    alpha:u8,
    zoom_milli:u16,
}
impl LoginReveal{
    pub(super) fn arm(&mut self,now:Instant){
        self.waiting_until=Some(now+WAIT);
        self.started_at=None;
        self.next=self.waiting_until;
        self.alpha=255;
    }
    /// Preserve the greeter's final wallpaper scale even on the initial KMS
    /// frame. The actual reveal deadline is armed after native startup.
    pub(super) fn prepare_zoom(&mut self){self.zoom_milli=ZOOM_START;}
    pub(super) fn arm_zoom(&mut self,now:Instant){
        self.prepare_zoom();
        self.waiting_until=Some(now+ZOOM_WAIT);
        self.started_at=None;
        self.next=self.waiting_until;
    }
    pub(super) fn zoom(&self)->f32{f32::from(self.zoom_milli.max(1000))/1000.0}
    pub(super) fn active(&self)->bool{self.alpha!=0 || self.zoom_milli>1000}
    pub(super) fn alpha(&self)->f32{f32::from(self.alpha)/255.0}
    pub(super) fn deadline(&self)->Option<Instant>{self.next}
    pub(super) fn note_presented(&mut self,now:Instant){
        if self.waiting_until.take().is_some(){
            self.started_at=Some(now);
            self.next=Some(now);
        }
    }
    pub(super) fn cancel(&mut self)->bool{
        let changed=self.active();
        *self=Self::default();
        changed
    }
    pub(super) fn service(&mut self,now:Instant,blocked:bool)->bool{
        if blocked{return self.cancel();}
        if self.next.is_none_or(|d|d>now){return false;}
        if self.waiting_until.is_some(){self.note_presented(now);}
        let Some(start)=self.started_at else{return false;};
        if self.zoom_milli>1000 {
            let fraction=(now.saturating_duration_since(start).as_secs_f32()/ZOOM_DURATION.as_secs_f32()).clamp(0.0,1.0);
            let zoom=1000+((ZOOM_START-1000) as f32*(1.0-fraction).powi(3)).round() as u16;
            let changed=zoom!=self.zoom_milli;
            self.zoom_milli=zoom;
            if zoom<=1000 { self.cancel(); }
            else { self.next=Some((now+ZOOM_STEP).min(start+ZOOM_DURATION)); }
            return changed;
        }
        let fraction=(now.saturating_duration_since(start).as_secs_f32()/FADE.as_secs_f32()).clamp(0.0,1.0);
        let alpha=(255.0*(1.0-fraction).powi(3)).round() as u8;
        let changed=alpha!=self.alpha;
        self.alpha=alpha;
        if fraction>=1.0 || alpha==0{
            self.cancel();
        }else{
            self.next=Some((now+STEP).min(start+FADE));
        }
        changed
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn staged_wallpaper_zoom_matches_greeter_then_settles(){
        let now=Instant::now();
        let mut reveal=LoginReveal::default();
        reveal.prepare_zoom();
        assert_eq!(reveal.zoom(),1.035);
        assert_eq!(reveal.alpha(),0.0);
        reveal.arm_zoom(now);
        assert!(!reveal.service(now+Duration::from_millis(100),false));
        reveal.note_presented(now+Duration::from_millis(100));
        assert!(!reveal.service(now+Duration::from_millis(100),false));
        assert!(reveal.service(now+Duration::from_millis(200),false));
        assert!(reveal.zoom()>1.0&&reveal.zoom()<1.035);
        assert!(reveal.service(now+Duration::from_millis(400),false));
        assert_eq!(reveal.zoom(),1.0);
        assert!(!reveal.active());
        assert_eq!(reveal.deadline(),None);
        reveal.arm_zoom(now);
        assert!(reveal.service(now,true));
        assert_eq!(reveal.zoom(),1.0);
    }
    #[test]
    fn reveal_waits_for_presented_scene_and_releases_all_deadlines(){
        let now=Instant::now();
        let mut reveal=LoginReveal::default();
        reveal.arm(now);
        assert!(reveal.active());
        assert_eq!(reveal.alpha(),1.0);
        assert!(!reveal.service(now+Duration::from_millis(100),false));
        reveal.note_presented(now+Duration::from_millis(100));
        assert!(!reveal.service(now+Duration::from_millis(100),false));
        assert!(reveal.service(now+Duration::from_millis(180),false));
        assert!(reveal.alpha()>0.0&&reveal.alpha()<1.0);
        assert!(reveal.service(now+Duration::from_millis(340),false));
        assert!(!reveal.active());
        assert_eq!(reveal.deadline(),None);
    }
    #[test]
    fn reveal_timeout_and_lock_cancel_are_bounded(){
        let now=Instant::now();
        let mut reveal=LoginReveal::default();
        reveal.arm(now);
        assert!(!reveal.service(now+WAIT,false));
        assert!(reveal.deadline().unwrap()<=now+WAIT+STEP);
        assert!(reveal.service(now+WAIT+FADE,false));
        reveal.arm(now);
        assert!(reveal.service(now,true));
        assert_eq!(reveal.deadline(),None);
    }
}

// A purely visual wallpaper crop. Never retains or reveals desktop buffers.
// The lock protocol and authentication remain authoritative over visibility.
const LOCK_ZOOM: u16 = 1060;
const LOCK_DURATION: Duration = Duration::from_millis(350);
const LOCK_STEP: Duration = Duration::from_millis(6);

// A bounded presentation barrier, not a security boundary. A disconnected,
// suspended or failed output must not leave composition forced forever.
const LOCK_PRESENT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
enum LockPresentGate {
    First { after_batch: u64 },
    Last { after_batch: u64 },
}

#[derive(Debug, Default)]
pub(super) struct LockScenery {
    zoom_milli: u16,
    from: u16,
    to: u16,
    // The same sample drives the wallpaper crop and group opacity.
    progress: f32,
    started: Option<Instant>,
    next: Option<Instant>,
    presented_unlock: bool,
    gate: Option<LockPresentGate>,
    outputs: std::collections::BTreeSet<u64>,
    pending_final: std::collections::BTreeSet<u64>,
}
impl LockScenery {
    pub(super) fn begin(&mut self, now: Instant, locked: bool, animate: bool) {
        self.presented_unlock = false;
        self.gate = None;
        self.outputs.clear();
        self.pending_final.clear();
        let from = self.zoom_milli.max(1000);
        let to = if locked { LOCK_ZOOM } else { 1000 };
        self.progress = if animate { 0.0 } else { 1.0 };
        self.from = from;
        self.to = to;
        self.zoom_milli = if animate { from } else { to };
        self.started = animate.then_some(now);
        self.next = animate.then_some(now + LOCK_STEP);
    }
    pub(super) fn zoom(&self) -> f32 { f32::from(self.zoom_milli.max(1000)) / 1000.0 }
    pub(super) fn active(&self) -> bool { self.started.is_some() || self.gate.is_some() }
    pub(super) fn begin_presented_unlock(&mut self, now: Instant, animate: bool,
        after_batch: u64, outputs: impl IntoIterator<Item=u64>) {
        self.begin(now, false, animate);
        self.outputs.extend(outputs);
        if !animate || self.outputs.is_empty() {
            self.begin(now, false, false);
            return;
        }
        self.presented_unlock = true;
        self.started = None;
        self.gate = Some(LockPresentGate::First { after_batch });
        self.next = Some(now + LOCK_PRESENT_TIMEOUT);
    }
    pub(super) fn note_presented(&mut self, now: Instant, batch: u64, output: u64) -> bool {
        if !self.outputs.contains(&output) { return false; }
        match self.gate {
            Some(LockPresentGate::First { after_batch }) if batch > after_batch => {
                self.gate = None;
                self.started = Some(now);
                self.next = Some(now + LOCK_STEP);
                true
            }
            Some(LockPresentGate::Last { after_batch }) if batch > after_batch => {
                self.pending_final.remove(&output);
                if self.pending_final.is_empty() {
                    self.gate = None;
                    self.presented_unlock = false;
                    self.next = None;
                    self.outputs.clear();
                    true
                } else { false }
            }
            _ => false,
        }
    }
    pub(super) fn output_added(&mut self, output: u64) {
        if self.presented_unlock {
            self.outputs.insert(output);
            if matches!(self.gate, Some(LockPresentGate::Last { .. })) {
                self.pending_final.insert(output);
            }
        }
    }
    pub(super) fn output_removed(&mut self, output: u64) -> bool {
        self.outputs.remove(&output);
        self.pending_final.remove(&output);
        if self.presented_unlock && (self.outputs.is_empty()
            || (matches!(self.gate, Some(LockPresentGate::Last { .. })) && self.pending_final.is_empty())) {
            self.begin(Instant::now(),false,false);
            true
        } else { false }
    }
    pub(super) fn service_presented(&mut self, now: Instant, animate: bool, latest_batch: u64) -> bool {
        if self.gate.is_some() {
            if !animate || self.next.is_some_and(|deadline| now >= deadline) {
                self.begin(now,false,false);
                return true;
            }
            return false;
        }
        let was_running = self.started.is_some();
        let changed = self.service(now, animate);
        if was_running && self.started.is_none() && self.presented_unlock && animate {
            self.pending_final.clone_from(&self.outputs);
            self.gate = Some(LockPresentGate::Last { after_batch: latest_batch });
            self.next = Some(now + LOCK_PRESENT_TIMEOUT);
            return true; // even if the eased opacity rounded to 1 earlier
        }
        if !animate { self.presented_unlock = false; self.outputs.clear(); }
        changed
    }
    pub(super) fn opacity(&self) -> f64 {
        if self.active() { f64::from(self.progress) } else { 1.0 }
    }
    pub(super) fn deadline(&self) -> Option<Instant> { self.next }
    pub(super) fn service(&mut self, now: Instant, animate: bool) -> bool {
        let Some(start) = self.started else { return false; };
        if animate && self.next.is_some_and(|deadline| now < deadline) { return false; }
        let progress = if animate {
            (now.saturating_duration_since(start).as_secs_f32() / LOCK_DURATION.as_secs_f32()).clamp(0.0, 1.0)
        } else { 1.0 };
        let eased = 1.0 - (1.0 - progress).powi(3);
        let zoom = (f32::from(self.from) + (f32::from(self.to) - f32::from(self.from)) * eased).round() as u16;
        let changed = zoom != self.zoom_milli || eased != self.progress;
        self.zoom_milli = zoom;
        self.progress = eased;
        if progress >= 1.0 {
            self.zoom_milli = self.to;
            self.started = None;
            self.next = None;
        } else {
            self.next = Some((now + LOCK_STEP).min(start + LOCK_DURATION));
        }
        changed
    }
}

#[cfg(test)]
mod lock_scenery_tests {
    use super::*;
    #[test]
    fn lock_and_unlock_zoom_are_bounded_and_retire_deadlines() {
        let now = Instant::now();
        let mut scene = LockScenery::default();
        scene.begin(now, true, true);
        assert_eq!(scene.zoom(), 1.0);
        assert_eq!(scene.opacity(),0.0);
        assert!(scene.service(now + Duration::from_millis(100), true));
        assert!(scene.opacity()>0.0 && scene.opacity()<1.0);
        assert!(scene.zoom() > 1.0 && scene.zoom() < 1.06);
        assert!(scene.service(now + LOCK_DURATION, true));
        assert_eq!(scene.zoom(), 1.06);
        assert!(!scene.active());
        assert_eq!(scene.deadline(), None);
        scene.begin(now + LOCK_DURATION, false, true);
        assert_eq!(scene.zoom(), 1.06);
        assert!(scene.service(now + LOCK_DURATION + Duration::from_millis(100), true));
        assert!(scene.zoom() > 1.0 && scene.zoom() < 1.06);
        scene.service(now + LOCK_DURATION * 2, true);
        assert_eq!(scene.zoom(), 1.0);
        assert_eq!(scene.deadline(), None);
    }
    #[test]
    fn interrupted_animation_preserves_crop_and_completes_opacity() {
        let now = Instant::now();
        let mut scene=LockScenery::default();
        scene.begin(now,true,true);
        scene.service(now+Duration::from_millis(90),true);
        let zoom=scene.zoom();
        scene.begin(now+Duration::from_millis(90),false,true);
        assert_eq!(scene.zoom(),zoom);
        assert_eq!(scene.opacity(),0.0);
        assert!(scene.service(now+Duration::from_millis(440),true));
        assert_eq!(scene.zoom(),1.0);
        assert_eq!(scene.opacity(),1.0);
        assert!(!scene.active());
    }
    #[test]
    fn unlock_waits_for_newly_presented_first_and_last_frames() {
        let now=Instant::now();
        let mut scene=LockScenery::default();
        scene.begin(now,true,false);
        scene.begin_presented_unlock(now,true,10,[1,2]);
        assert!(scene.active());
        assert_eq!(scene.opacity(),0.0);
        assert!(!scene.note_presented(now,10,1));
        assert!(!scene.service_presented(now+Duration::from_millis(500),true,12));
        let first=now+Duration::from_millis(600);
        assert!(scene.note_presented(first,11,1));
        assert_eq!(scene.opacity(),0.0);
        assert!(scene.service_presented(first+LOCK_DURATION,true,20));
        assert_eq!(scene.opacity(),1.0);
        assert!(scene.active());
        assert!(!scene.note_presented(first+LOCK_DURATION,20,1));
        assert!(!scene.note_presented(first+LOCK_DURATION,21,1));
        assert!(scene.active());
        assert!(scene.note_presented(first+LOCK_DURATION,22,2));
        assert!(!scene.active());
        assert_eq!(scene.deadline(),None);
    }
    #[test]
    fn presentation_barriers_retire_on_output_loss_or_timeout() {
        let now=Instant::now();
        let mut scene=LockScenery::default();
        scene.begin_presented_unlock(now,true,10,[1]);
        assert!(scene.output_removed(1));
        assert!(!scene.active());
        scene.begin_presented_unlock(now,true,10,[1]);
        assert!(scene.service_presented(now+LOCK_PRESENT_TIMEOUT,true,11));
        assert!(!scene.active());
    }
    #[test]
    fn disabling_animation_settles_without_a_timer() {
        let now = Instant::now();
        let mut scene = LockScenery::default();
        scene.begin(now, true, false);
        assert_eq!(scene.zoom(), 1.06);
        assert_eq!(scene.deadline(), None);
        scene.begin(now, false, true);
        assert!(scene.service(now, false));
        assert_eq!(scene.zoom(), 1.0);
        assert!(!scene.active());
    }
}
