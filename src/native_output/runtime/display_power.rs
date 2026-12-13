//! Experimental, single-head, lock-only DPMS; no session/seat impersonation.
use super::*;
use std::time::{Duration,Instant};
#[derive(Default)]
pub(super) struct DisplayPower{
    enabled:bool,
    off:bool,
    wake_retry:Option<Instant>,
    wake_failures:u8,
    recovery_keys:DpmsRecoveryKeys,
    retry_not_before:Option<Instant>,
}
impl DisplayPower{
    pub(super) fn from_environment()->Self{
        Self{enabled:std::env::var_os("TYPHON_EXPERIMENTAL_LOCK_DPMS").as_deref()==Some(std::ffi::OsStr::new("1")),..Self::default()}
    }
    pub(super) fn off(&self)->bool{self.off}
    pub(super) fn recovered(&mut self){self.off=false;self.wake_retry=None;self.retry_not_before=None;self.wake_failures=0;self.recovery_keys=DpmsRecoveryKeys::default();}
}
// Only physical Ctrl/Alt state is retained while display recovery fails.
// Ordinary input is discarded; the recovery VT chord is never forwarded.
#[derive(Default)]
struct DpmsRecoveryKeys{
    modifiers:std::collections::HashSet<(KeyboardDeviceId,u16)>,
}
impl DpmsRecoveryKeys{
    fn observe(&mut self,event:NativeKeyboardInputEvent)->Option<u8>{
        match event{
            NativeKeyboardInputEvent::SourceRemoved{device}=>{
                self.modifiers.retain(|(source,_)|*source!=device);
            }
            NativeKeyboardInputEvent::Key{device,code,pressed}=>{
                if matches!(code,KEY_LEFTCTRL|KEY_RIGHTCTRL|KEY_LEFTALT|KEY_RIGHTALT){
                    if pressed{
                        if self.modifiers.len()<256{self.modifiers.insert((device,code));}
                    }else{self.modifiers.remove(&(device,code));}
                }else if pressed{
                    let ctrl=self.modifiers.iter().any(|(_,key)|matches!(*key,KEY_LEFTCTRL|KEY_RIGHTCTRL));
                    let alt=self.modifiers.iter().any(|(_,key)|matches!(*key,KEY_LEFTALT|KEY_RIGHTALT));
                    if ctrl&&alt{return vt_number_for_function_key(code);}
                }
            }
        }
        None
    }
}
impl DisplayPower{
    pub(super) fn recovery_vt(&mut self,events:&[NativeHardwareInputEvent])->Option<u8>{
        let mut requested=None;
        for event in events{
            if let NativeHardwareInputEvent::Keyboard(key)=*event{
                let vt=self.recovery_keys.observe(key);
                if requested.is_none(){requested=vt;}
            }
        }
        if requested.is_some(){self.recovery_keys=DpmsRecoveryKeys::default();}
        requested
    }
}
#[cfg(test)]
#[test]
fn dpms_recovery_vt_requires_physical_modifiers_and_retires_removed_device(){
    let a=KeyboardDeviceId::from_raw(1).unwrap();
    let b=KeyboardDeviceId::from_raw(2).unwrap();
    let mut keys=DpmsRecoveryKeys::default();
    let key=|device,code,pressed|NativeKeyboardInputEvent::Key{device,code,pressed};
    assert_eq!(keys.observe(key(a,KEY_F1,true)),None);
    assert_eq!(keys.observe(key(a,KEY_LEFTCTRL,true)),None);
    assert_eq!(keys.observe(key(b,KEY_LEFTALT,true)),None);
    assert_eq!(keys.observe(key(a,KEY_F1,true)),Some(1));
    keys.observe(NativeKeyboardInputEvent::SourceRemoved{device:b});
    assert_eq!(keys.observe(key(a,KEY_F1,true)),None);
    keys.observe(key(a,KEY_RIGHTALT,true));
    keys.observe(key(a,KEY_LEFTCTRL,false));
    assert_eq!(keys.observe(key(a,KEY_F1,true)),None);
}
fn wake_retry_delay(failures:u8)->Duration{
    Duration::from_secs(1u64<<u32::from(failures.saturating_sub(1).min(5)))
}
#[cfg(test)]
#[test]
fn dpms_wake_retry_is_bounded_and_backed_off(){
    assert_eq!(wake_retry_delay(1),Duration::from_secs(1));
    assert_eq!(wake_retry_delay(3),Duration::from_secs(4));
    assert_eq!(wake_retry_delay(255),Duration::from_secs(32));
}
fn eligible(locked:bool,active:bool,running:bool,single:bool,settled:bool)->bool{
    locked&&active&&running&&single&&settled
}
impl NativeRuntime{
    pub(super) fn dpms_deadline(&mut self,now:Instant)->Option<Instant>{
        if !self.display_power.enabled||self.display_power.off||self.parked_head_count()!=0||(self.head.modern_color.is_none()&&self.head.kms_backend.atomic().is_none()){return None;}
        self.server.locked_dpms_deadline().map(|deadline|deadline.max(self.display_power.retry_not_before.unwrap_or(now)).max(now+Duration::from_millis(10)))
    }
    pub(super) fn dpms_wake_deadline(&self)->Option<Instant>{self.display_power.wake_retry}
    pub(super) fn try_enter_dpms(&mut self)->NativeResult<bool>{
        if !self.display_power.enabled||self.display_power.off||!self.session.permits_output()||!self.shutdown.is_running()||self.parked_head_count()!=0{return Ok(false);}
        let now=Instant::now();
        if self.display_power.retry_not_before.is_some_and(|d|d>now)||!self.server.locked_dpms_deadline().is_some_and(|d|d<=now){return Ok(false);}
        let settled=!self.head.scanout_destroyed
            && !self.input_epoch.backlog_pending()
            && self.input_epoch.active_id().is_none()
            && self.head.pending_dmabuf_release_fence.is_none()
            && !self.server.has_pending_screen_capture()
            && !self.head.scanout.page_flip_pending()
            && !self.head.scanout.ready_frame_queued()
            && !self.head.scanout.render_worker_busy()
            && self.head.pending_render_worker_completion.is_none()
            && self.head.pending_render_worker_identity.is_none()
            && self.head.pending_render_worker_capture.is_none()
            && self.head.pending_output_configuration.is_none()
            && self.head.output_configuration_transactions.deadline_ns().is_none()
            && self.head.output_render_fence_token.is_none()
            && !self.head.atomic_commit_arbiter.atomic_commit_pending()
            && self.head.atomic_cursor.as_ref().is_none_or(|c|c.pending_token().is_none())
            && !matches!(&*self.head.scanout, NativeScanoutBackend::AtomicEglGbm(scanout) if scanout.overlay_may_hold_client_buffer())
            && self.head.output_transactions.active_count()==0
            && self.head.scanout.direct_scanout_presented_info().is_none()
            && self.head.scanout.direct_scanout_submitted_info().is_none()
            && self.head.kms_commit_worker.as_ref().is_none_or(|w|w.queue_depth()==0&&!w.submission_active());
        if !eligible(self.server.lock_confirmed_for_dpms(),self.session.permits_output(),self.shutdown.is_running(),self.parked_head_count()==0,settled){
            self.display_power.retry_not_before=Some(now+Duration::from_secs(1));return Ok(true);
        }
        let result=if let Some(lifecycle)=self.head.modern_color.as_mut(){
            let Some(worker)=self.head.kms_commit_worker.as_ref() else{return Ok(false);};
            let Some(result)=worker.with_idle_control_boundary(||lifecycle.set_display_power(false,false)) else{
                self.display_power.retry_not_before=Some(now+Duration::from_secs(1));return Ok(true);
            };
            result
        }else{
            let Some(backend)=self.head.kms_backend.atomic() else{return Ok(false);};
            backend.set_display_power(false)
        };
        match result{
            Ok(())=>{
                self.display_power.off=true;self.display_power.retry_not_before=None;
                self.server.clear_keyboard_transient_state_for_session_switch();
                self.input_state.clear_pressed_state_for_session_switch();
                self.server.restore_keyboard_focus_after_session_switch();
                self.suspend_wallpaper_watches();
                eprintln!("astrea-dpms event=off");
                Ok(true)
            }
            Err(error)=>{eprintln!("astrea-dpms event=off_rejected error={error}");self.display_power.retry_not_before=Some(now+Duration::from_secs(30));Ok(true)}
        }
    }
    pub(super) fn wake_dpms_if_needed(&mut self,wakeup:&NativeWakeup)->NativeResult<()>{
        if !self.display_power.off||!self.session.permits_output()||!self.shutdown.is_running(){return Ok(());}
        let now=Instant::now();
        // A rejected ACTIVE commit must never turn input traffic into a
        // tight loop of blocking DRM requests.
        if self.display_power.wake_retry.is_some_and(|d|d>now){return Ok(());}
        let requested=wakeup.reasons.input()||wakeup.reasons.controller()||wakeup.reasons.control()
            ||wakeup.reasons.drm_hotplug()||!self.server.lock_confirmed_for_dpms()
            ||self.display_power.wake_retry.is_some_and(|d|d<=now);
        if !requested{return Ok(());}
        let failures=self.display_power.wake_failures;
        let Some(result)=self.wake_display_with_scheduled_color(failures>0) else {
            self.display_power.wake_retry=Some(now+Duration::from_secs(1));
            self.arm_suspended_deadline()?;return Ok(());
        };
        match result{
            Ok(())=>{
                self.display_power.recovered();
                self.greeter_night_shift_due = true;
                self.server.note_output_color_change();
                self.server.notify_user_activity();
                self.queued_redraw_requested=true;
                self.head.presentation_deadline.invalidate(Duration::from_nanos(self.head.output_refresh_rate.interval_ns()));
                self.head.scheduled_presentation_target=None;
                self.head.render_latch_target=None;
                self.head.render_journal.reset();
                self.head.adaptive_buffering.reset();
                self.server.invalidate_commit_timing_targets();
                self.rescan_connector_inventory("dpms_wake");
                self.arm_runtime_deadline()?;
                eprintln!("astrea-dpms event=on recovery={}",failures>0);
            }
            Err(error)=>{
                self.display_power.wake_failures=failures.saturating_add(1);
                let delay=wake_retry_delay(self.display_power.wake_failures);
                eprintln!("astrea-dpms event=wake_rejected attempt={} retry_ms={} error={error}",
                    self.display_power.wake_failures,delay.as_millis());
                self.display_power.wake_retry=Some(Instant::now()+delay);
                self.arm_suspended_deadline()?;
            }
        }
        Ok(())
    }
}
#[cfg(test)]
#[test]
fn dpms_requires_confirmed_lock_active_seat_single_head_and_settled_ownership(){
    assert!(eligible(true,true,true,true,true));
    for i in 0..5 {let mut args=[true;5];args[i]=false;assert!(!eligible(args[0],args[1],args[2],args[3],args[4]));}
}
