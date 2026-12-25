use super::kms_worker_startup::start_kms_commit_worker;
use super::*;
use crate::native_output::kms_worker::{KmsCommitWorkerHandle, KmsCommitWorkerPolicy};
use oblivion_one::compositor::gpu_protocol_capabilities::{
    GpuFormat, GpuProtocolCapabilities, GpuProtocolProbe, inspect_render_node,
};
use oblivion_one::compositor::{
    KeyboardConfig, PresentedFramePublication, PresentedLifecycleScene,
};
use oblivion_one::control_snapshots::KeyboardConfigurationPersistence;
use oblivion_one::cursor_manager::{CursorThemeManager, SystemCursorThemeLoader};
use oblivion_one::cursor_persistence::CursorConfigurationStore;
use oblivion_one::cursor_theme::{CompositorCursorImage, install_shared_compositor_cursor};
use oblivion_one::keyboard_persistence::{
    KeyboardConfigurationStore, KeyboardPersistenceError, KeyboardPersistenceWorker,
};
use oblivion_one::native::dmem_foreground::{DmemForeground, DmemForegroundPolicy, DmemPaths};
use oblivion_one::native::kms::{AtomicDiscovery, AtomicKmsError, KmsBackendKind};
use std::{
    fs::OpenOptions,
    os::{fd::AsFd, unix::fs::MetadataExt},
    sync::Arc,
};

fn publish_scanout_runtime_capabilities(
    server: &mut OwnCompositorServer,
    scanout: &NativeScanoutBackend,
) {
    server.set_lifecycle_animation_renderer_capabilities(
        scanout.lifecycle_animation_available(),
        scanout.squash_animation_available(),
    );
    server.set_material_runtime_capabilities(scanout.material_runtime_capabilities());
    server.set_material_program_rendering_available(scanout.material_program_rendering_available());
}

fn keyboard_persistence_snapshot(
    result: Result<KeyboardConfig, KeyboardPersistenceError>,
) -> (Option<KeyboardConfig>, KeyboardConfigurationPersistence) {
    match result {
        Ok(config) => (Some(config), KeyboardConfigurationPersistence::Persisted),
        Err(KeyboardPersistenceError::Missing) => (None, KeyboardConfigurationPersistence::Missing),
        Err(KeyboardPersistenceError::Invalid) => (None, KeyboardConfigurationPersistence::Invalid),
        Err(KeyboardPersistenceError::Insecure) => {
            (None, KeyboardConfigurationPersistence::Insecure)
        }
        Err(_) => (None, KeyboardConfigurationPersistence::Unavailable),
    }
}
pub(super) fn log_native_runtime_bootstrap(
    server: &OwnCompositorServer,
    bootstrap: &NativeOutputBootstrap,
    session_probe: &NativeSessionProbe,
    vrr_policy: VrrPolicy,
    vrr_policy_source: oblivion_one::display_vrr::VrrPolicySource,
    startup_app: Option<&Vec<String>>,
    perf: NativePerfLogger,
) {
    println!("Opening native output backend.");
    println!("Wayland socket active: {}", server.socket_name());
    println!(
        "runtime dir: {}",
        display_optional_path(bootstrap.runtime_dir.as_deref())
    );
    println!(
        "kms device: {}",
        display_optional_path(bootstrap.kms_device.as_deref())
    );
    println!(
        "render device: {}",
        display_optional_path(bootstrap.render_device.as_deref())
    );
    println!("selected output: pending KMS target selection");
    println!(
        "native VRR policy: {} (source: {})",
        vrr_policy.as_str(),
        vrr_policy_source.as_str()
    );
    println!("native VRR capability: pending live atomic DRM discovery");
    match bootstrap.kms_resources.as_ref() {
        Ok(Some(resources)) => {
            println!(
                "kms resources: {} crtc(s), {} connector(s), {} encoder(s)",
                resources.crtc_count, resources.connector_count, resources.encoder_count
            );
            println!(
                "kms connected connectors: {}",
                resources.connected_connector_count
            );
        }
        Ok(None) => println!("kms resources: missing"),
        Err(error) => println!("kms resources: unavailable ({error})"),
    }
    println!(
        "native session input target: {}",
        session_probe.plan.input_strategy.as_str()
    );
    println!(
        "native session output target: {}",
        session_probe.plan.output_strategy.as_str()
    );
    println!("native session backend: libseat-managed input/DRM + GBM pageflip fallback");
    perf.log("native.start", || {
        vec![
            NativePerfField::str("socket", server.socket_name()),
            NativePerfField::str(
                "kms_device",
                display_optional_path(bootstrap.kms_device.as_deref()),
            ),
            NativePerfField::str(
                "render_device",
                display_optional_path(bootstrap.render_device.as_deref()),
            ),
            NativePerfField::str("vrr_policy", vrr_policy.as_str()),
            NativePerfField::str("vrr_policy_source", vrr_policy_source.as_str()),
            NativePerfField::str("input_target", session_probe.plan.input_strategy.as_str()),
            NativePerfField::str("output_target", session_probe.plan.output_strategy.as_str()),
        ]
    });
    for warning in session_probe.plan.warnings() {
        eprintln!("native session: {warning}");
    }
    if let Some(command) = startup_app {
        println!("startup app command deferred until native scanout is ready: {command:?}");
        perf.log("app.deferred", || {
            vec![
                NativePerfField::usize("argc", command.len()),
                NativePerfField::str("command", command.join(" ")),
            ]
        });
    }
}
/// Cold-start output availability is not a compositor crash. Subscribe before
/// re-probing so a connector arriving between the first query and wait is
/// not missed. No renderer, input consumer or startup app is created here.
fn wait_for_startup_output<T>(
    kms: &fs::File,
    seat: Option<&NativeSeatSession>,
    mut select: impl FnMut() -> io::Result<Option<T>>,
) -> NativeResult<T> {
    // The seat may have been revoked after opening DRM. Process pending
    // seat events before any connector ioctl, including the fast path.
    let seat_active = || -> io::Result<bool> {
        if let Some(seat) = seat {
            seat.dispatch()?;
            seat.acknowledge_disable()?;
            let _ = seat.drain_events();
            Ok(seat.active.get() && !seat.disable_pending.get())
        } else { Ok(true) }
    };
    if seat_active()? && let Some(selection) = select()? {
        return Ok(selection);
    }
    eprintln!("native KMS: waiting for a usable physical output (no render loop)");
    let mut monitor = fs::read_link(format!("/proc/self/fd/{}",kms.as_raw_fd()))
        .and_then(|path| DrmHotplugMonitor::open(&path)).ok();
    let mut signals = ChildSupervisor::with_sigchld_reaper()?;
    let signal_fd = signals.signal_fd().expect("startup signal descriptor");
    let seat_fd = seat.map(NativeSeatSession::event_fd).transpose()?.unwrap_or(-1);
    let mut needs_probe = true; // close query/subscribe race
    let mut was_active = false;
    let mut next_probe = Instant::now();
    loop {
        signals.poll_runtime_signals()?;
        if let Some(signal) = signals.take_termination_signal() {
            return Err(io::Error::new(io::ErrorKind::Interrupted,
                format!("output wait cancelled by {}",signal.as_str())).into());
        }
        let active = seat_active()?;
        let now = Instant::now();
        if active && (needs_probe || !was_active || now >= next_probe) {
            needs_probe = false;
            next_probe = now + Duration::from_secs(1);
            if let Some(selection) = select()? {
                eprintln!("native KMS: physical output became available; continuing startup");
                return Ok(selection);
            }
        }
        was_active = active;
        let mut fds = [
            libc::pollfd { fd: signal_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: seat_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: monitor.as_ref().map_or(-1,DrmHotplugMonitor::raw_fd),
                events: libc::POLLIN, revents: 0 },
        ];
        // Unrelated uevents must not force a fresh EDID probe. Keep the
        // periodic fallback absolute so event traffic cannot starve it.
        let timeout = if active {
            next_probe.saturating_duration_since(Instant::now()).as_millis().max(1).min(1000) as i32
        } else { -1 };
        let result = unsafe { libc::poll(fds.as_mut_ptr(),fds.len() as libc::nfds_t,timeout) };
        if result < 0 {
            let error=io::Error::last_os_error();
            if error.kind()==io::ErrorKind::Interrupted { continue; }
            return Err(error.into());
        }
        let failed=libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
        if fds[..2].iter().any(|fd| fd.fd>=0 && fd.revents & failed != 0) {
            return Err(io::Error::other("startup output wait lost signal/seat authority").into());
        }
        if fds[2].revents & failed != 0 {
            monitor=None;
        } else if fds[2].revents & libc::POLLIN != 0 {
            match monitor.as_ref().map(DrmHotplugMonitor::drain) {
                Some(Ok(drain)) => needs_probe |= drain.hotplug,
                Some(Err(_)) => monitor=None,
                None => {}
            }
        }
    }
}

fn startup_connector_unavailable(file: &fs::File, connector: u32) -> bool {
    ConnectorInventory::query(file).is_ok_and(|inventory| {
        !inventory.entry(connector).is_some_and(|entry| entry.connected && entry.mode_count>0)
    })
}

fn startup_topology_rejection(error: &AtomicKmsError) -> bool {
    matches!(error.kind,AtomicKmsErrorKind::MissingObject | AtomicKmsErrorKind::TestOnlyRejected
        | AtomicKmsErrorKind::InitialCommitRejected)
}

#[cfg(test)]
mod startup_output_wait_tests {
    use super::*;

    #[test]
    fn only_preownership_topology_errors_are_retryable() {
        for kind in [AtomicKmsErrorKind::MissingObject,AtomicKmsErrorKind::TestOnlyRejected,
            AtomicKmsErrorKind::InitialCommitRejected] {
            assert!(startup_topology_rejection(&AtomicKmsError::new(kind,"test")));
        }
        for kind in [AtomicKmsErrorKind::PermissionOrSession,AtomicKmsErrorKind::DeviceLost,
            AtomicKmsErrorKind::Io,AtomicKmsErrorKind::RestoreFailed] {
            assert!(!startup_topology_rejection(&AtomicKmsError::new(kind,"test")));
        }
    }
    #[test]
    fn connected_output_takes_fast_path_without_waiting() {
        let file=fs::File::open("/dev/null").unwrap();
        let mut probes=0;
        let found=wait_for_startup_output(&file,None,||{
            probes+=1;
            Ok(Some(42))
        }).unwrap();
        assert_eq!(found,42);
        assert_eq!(probes,1);
    }

    #[test]
    fn missing_output_retries_and_accepts_late_monitor_without_restart() {
        // A non-DRM fd ensures no uevent source; exercise the timed fallback
        // without touching the running compositor or any real connector.
        let file=fs::File::open("/dev/null").unwrap();
        let mut probes=0;
        let found=wait_for_startup_output(&file,None,||{
            probes+=1;
            Ok((probes==3).then_some(165))
        }).unwrap();
        assert_eq!(found,165);
        assert_eq!(probes,3);
    }

    #[test]
    fn genuine_drm_error_is_not_reclassified_as_missing_monitor() {
        let file=fs::File::open("/dev/null").unwrap();
        let result=wait_for_startup_output::<()>(&file,None,||
            Err(io::Error::new(io::ErrorKind::PermissionDenied,"denied")));
        assert!(result.unwrap_err().to_string().contains("denied"));
    }
}

enum NativeKmsStartupPlan {
    Atomic {
        discovery: Box<AtomicDiscovery>,
    },
    Legacy {
        atomic_fallback_reason: Option<AtomicKmsError>,
    },
}
fn build_native_kms_startup_plan(
    policy: KmsPolicy,
    scanout: NativeScanoutKind,
    discovery: Result<AtomicDiscovery, AtomicKmsError>,
) -> NativeResult<NativeKmsStartupPlan> {
    let decision = decide_native_kms_startup(
        policy,
        scanout,
        discovery.as_ref().map(|_| ()).map_err(Clone::clone),
    )?;
    match decision {
        NativeKmsStartupDecision::Atomic => match discovery {
            Ok(discovery) => Ok(NativeKmsStartupPlan::Atomic {
                discovery: Box::new(discovery),
            }),
            Err(error) => Err(error.into()),
        },
        NativeKmsStartupDecision::Legacy {
            atomic_fallback_reason,
        } => Ok(NativeKmsStartupPlan::Legacy {
            atomic_fallback_reason,
        }),
    }
}
struct NativeRuntimeBootstrapTail {
    secondary_heads: Vec<crate::native_output::output::NativeSecondaryHeadPlan>,
    server: OwnCompositorServer,
    output_id: OutputId,
    keyboard_store: KeyboardConfigurationStore,
    cursor_image: Arc<CompositorCursorImage>,
    cursor_manager: CursorThemeManager,
    perf: NativePerfLogger,
    kms: NativeDrmDevice,
    kms_backend: KmsBackendSelection,
    target: NativeAppliedOutputConfiguration,
    output_capabilities: NativeOutputCapabilities,
    mode_label: String,
    output_refresh_rate: oblivion_one::compositor::OutputRefreshRate,
    drm_session_generation: DrmSessionGeneration,
    output_epoch: OutputEpochId,
    drm_timestamp_clock: DrmTimestampClock,
    presentation_clock: PresentationClock,
    scanout: NativeScanoutBackend,
    frame_renderer: NativeFrameRenderer,
    input_state: NativeInputState,
    cursor_preference: NativeCursorPreference,
    cursor_scheduling_policy: NativeCursorSchedulingPolicy,
    direct_scanout_preference: NativeDirectScanoutPreference,
    pre_kms_atomic_cursor: Option<NativeAtomicCursor>,
    pre_kms_legacy_cursor: Option<NativeLegacyHardwareCursor>,
    cursor_render_mode: NativeCursorRenderMode,
    input_plan: NativeInputBackendPlan,
    controller_policy: ControllerPolicy,
    seat_session: Option<NativeSeatSession>,
    startup_app: Option<Vec<String>>,
    effective_app_gpu_policy: EffectiveCompositorAppGpuPolicy,
    dmabuf_feedback_compatibility: DmabufFeedbackCompatibility,
    dmabuf_feedback_compat_metrics: DmabufFeedbackCompatibilityMetrics,
    vrr_policy: VrrPolicy,
    vrr_policy_source: oblivion_one::display_vrr::VrrPolicySource,
    initial_presented_scene: NativeFrameSceneSnapshot,
    activation_job: Option<crate::ActivationEnvironmentJob>,
    native_wallpaper_ready: bool,
}
impl NativeRuntime {
    fn finish_bootstrap(
        parts: NativeRuntimeBootstrapTail,
        output_mode_mutation_policy: super::output_configuration::OutputModeMutationPolicy,
        termination: &mut Option<NativeTerminationJournal>,
    ) -> NativeResult<Self> {
        let NativeRuntimeBootstrapTail {
            secondary_heads,
            mut server,
            output_id,
            keyboard_store,
            cursor_image,
            mut cursor_manager,
            perf,
            kms,
            kms_backend,
            target,
            output_capabilities,
            mode_label,
            output_refresh_rate,
            drm_session_generation,
            output_epoch,
            drm_timestamp_clock,
            presentation_clock,
            mut scanout,
            mut frame_renderer,
            mut input_state,
            cursor_preference,
            cursor_scheduling_policy,
            direct_scanout_preference,
            pre_kms_atomic_cursor: atomic_cursor,
            pre_kms_legacy_cursor,
            mut cursor_render_mode,
            input_plan,
            controller_policy,
            seat_session,
            startup_app,
            effective_app_gpu_policy,
            dmabuf_feedback_compatibility,
            dmabuf_feedback_compat_metrics,
            vrr_policy,
            vrr_policy_source,
            initial_presented_scene,
            activation_job,
            native_wallpaper_ready,
        } = parts;
        let output_generation = output_epoch.get();
        let mut legacy_cursor = pre_kms_legacy_cursor;
        scanout.finish_initial_scanout();
        if let Some(cursor) = legacy_cursor.as_mut() {
            let (cursor_x, cursor_y) = input_state.cursor_position();
            if let Err(error) = cursor
                .enable()
                .and_then(|()| cursor.move_to(cursor_x, cursor_y))
            {
                if cursor_preference == NativeCursorPreference::Hardware {
                    return Err(error.into());
                }
                eprintln!(
                    "native cursor: hardware cursor activation failed: {error}; using software"
                );
                legacy_cursor = None;
                cursor_render_mode = NativeCursorRenderMode::Software;
                let fallback_damage = NativeOutputDamage::full_output(target.width, target.height);
                let fallback_resolved_scene = ResolvedNativeFrameScene::from_server(&server);
                let fallback_paint = scanout
                    .paint_server_frame(
                        &mut frame_renderer,
                        &fallback_resolved_scene,
                        &server,
                        &input_state,
                        cursor_render_mode,
                        &fallback_damage,
                    )?
                    .require_rendered("software cursor fallback")?;
                perf.log("native.frame", || {
                    let mut fields = fallback_paint.fields();
                    fields.extend(fallback_damage.fields());
                    fields.extend([
                        NativePerfField::str("phase", "cursor-fallback"),
                        NativePerfField::str("mode", mode_label.clone()),
                        NativePerfField::str("cursor", cursor_render_mode.as_str()),
                        NativePerfField::usize("surfaces", server.renderable_surfaces().len()),
                        NativePerfField::u64("render_generation", server.render_generation()),
                        NativePerfField::str(
                            "render_cause",
                            server.render_generation_cause().as_str(),
                        ),
                    ]);
                    fields
                });
                scanout.present(
                    &kms_backend,
                    None,
                    oblivion_one::compositor::OutputPresentationMode::Vsync,
                    oblivion_one::compositor::DrmContentType::Graphics,
                )?;
                perf.log("native.cursor", || {
                    vec![
                        NativePerfField::str("backend", cursor_render_mode.as_str()),
                        NativePerfField::str("policy", cursor_preference.as_str()),
                        NativePerfField::str("fallback", "activation_failed"),
                        NativePerfField::str("error", error.to_string()),
                    ]
                });
            } else {
                println!(
                    "native cursor backend active: hardware ({}x{})",
                    cursor.width, cursor.height
                );
                perf.log("native.cursor", || {
                    vec![
                        NativePerfField::str("backend", cursor_render_mode.as_str()),
                        NativePerfField::str("policy", cursor_preference.as_str()),
                        NativePerfField::u64("width", u64::from(cursor.width)),
                        NativePerfField::u64("height", u64::from(cursor.height)),
                    ]
                });
            }
        } else if let Some(cursor) = atomic_cursor.as_ref() {
            println!(
                "atomic cursor: plane selected id={} size={}x{} format=0x{:08x} modifier={}",
                cursor.plane.plane_id,
                cursor.current().width,
                cursor.current().height,
                cursor.plane.format_modifier.fourcc,
                cursor.plane.format_modifier.modifier,
            );
            println!(
                "native cursor backend active: atomic hardware ({}x{})",
                cursor.current().width,
                cursor.current().height
            );
            perf.log("native.cursor", || {
                vec![
                    NativePerfField::str("backend", "hardware"),
                    NativePerfField::str("implementation", "atomic-plane"),
                    NativePerfField::str("policy", cursor_preference.as_str()),
                    NativePerfField::u64("width", u64::from(cursor.current().width)),
                    NativePerfField::u64("height", u64::from(cursor.current().height)),
                ]
            });
        } else {
            println!("native cursor backend active: software");
            perf.log("native.cursor", || {
                vec![
                    NativePerfField::str("backend", cursor_render_mode.as_str()),
                    NativePerfField::str("policy", cursor_preference.as_str()),
                ]
            });
        }

        println!("native scanout active; press Alt+P to stop");
        let mut input_devices = NativeInputBackend::open(
            input_plan,
            target.width,
            target.height,
            seat_session.clone(),
        )?;
        let pointer_control = oblivion_one::pointer_control::PointerControlState::from_environment();
        input_devices.set_pointer_configuration(pointer_control.configuration());
        let shortcut_control =
            oblivion_one::shortcut_control::ShortcutControlState::from_environment();
        // The greeter runs no shortcuts at all.
        if !server.greeter_mode() {
            input_state.set_shortcuts(shortcut_control.configuration());
        }
        input_devices.set_keyboard_leds(server.keyboard_leds());
        println!(
            "native input backend active: {}",
            input_devices.kind().as_str()
        );
        perf.log("native.input", || {
            vec![
                NativePerfField::str("backend", input_devices.kind().as_str()),
                NativePerfField::u64("width", u64::from(target.width)),
                NativePerfField::u64("height", u64::from(target.height)),
            ]
        });
        set_fd_nonblocking(kms.file().as_raw_fd())?;
        // Create the signalfd before any native worker thread. SIGCHLD and the
        // four compositor termination signals are blocked by the calling
        // thread and inherited by every worker created below, keeping
        // process-directed delivery pending for the supervisor's signalfd.
        let mut process_supervisor = ChildSupervisor::with_sigchld_reaper()?;
        let requested_worker_policy = KmsCommitWorkerPolicy::parse(
            std::env::var("OBLIVION_ONE_KMS_COMMIT_WORKER")
                .ok()
                .as_deref(),
        )
        .map_err(io::Error::other)?;
        let (kms_commit_worker, kms_commit_worker_transport, kms_commit_worker_startup) =
            start_kms_commit_worker(requested_worker_policy, &kms_backend)?;
        if let Some(seat) = seat_session.as_ref() {
            seat.install_pre_disable_quiesce_authority(
                kms_commit_worker
                    .as_ref()
                    .map(KmsCommitWorkerHandle::quiesce_authority),
            );
        }
        println!(
            "native KMS commit worker: requested={} effective={} startup={}",
            requested_worker_policy.as_str(),
            kms_commit_worker_transport.as_str(),
            kms_commit_worker_startup.as_str(),
        );
        perf.log("native.kms_commit_worker", || {
            vec![
                NativePerfField::str("requested", requested_worker_policy.as_str()),
                NativePerfField::str("effective", kms_commit_worker_transport.as_str()),
                NativePerfField::str("startup", kms_commit_worker_startup.as_str()),
            ]
        });
        let refresh_interval_ns = output_refresh_rate.interval_ns();
        let acquire_notifier = DrmAcquirePointNotifier;
        let acquire_watches = ExplicitSyncWatchRegistry::new(refresh_interval_ns, output_epoch);
        server.enable_external_acquire_readiness();
        let mut event_loop = NativeEventLoop::new()?;
        let controller_manager = (controller_policy == ControllerPolicy::Observe)
            .then(|| ControllerManager::new(controller_policy));
        let greeter_mode=server.greeter_mode();
        let control_server = create_native_control_server(&mut event_loop, &server)?;
        let system_action_transport = if greeter_mode {NativeSystemActionTransport::unavailable()} else {match oblivion_one::xdg_runtime_dir() {
            Ok(runtime_dir) => match NativeSystemActionTransport::bind(
                &mut event_loop,
                &runtime_dir,
                server.socket_name(),
            ) {
                Ok(transport) => transport,
                Err(error) => {
                    eprintln!("native system-action transport unavailable: {error}");
                    NativeSystemActionTransport::unavailable()
                }
            },
            Err(error) => {
                eprintln!("native system-action transport unavailable: {error}");
                NativeSystemActionTransport::unavailable()
            }
        }};
        let dmem_foreground = DmemForeground::start(
            if greeter_mode {DmemForegroundPolicy::Off}else{DmemForegroundPolicy::from_env()},
            DmemPaths::production(),
            unsafe { libc::geteuid() },
            std::process::id(),
        );
        // The greeter uses a fixed system cursor theme and has no
        // control endpoint for runtime cursor configuration.
        let cursor_io_worker = if greeter_mode { None } else { Some(cursor_manager.start_io_worker()?) };
        let cursor_io_worker_reactor_token = cursor_io_worker.as_ref()
            .map(|worker| event_loop.register(worker.event_fd(), NativeEventSource::CursorIoWorker))
            .transpose()?;
        let keyboard_persistence_worker = if greeter_mode {None}else{KeyboardPersistenceWorker::new(keyboard_store).ok()};
        let keyboard_persistence_worker_reactor_token = keyboard_persistence_worker
            .as_ref()
            .map(|worker| {
                event_loop.register(
                    worker.event_fd(),
                    NativeEventSource::KeyboardPersistenceWorker,
                )
            })
            .transpose()?;
        let output_configuration_persistence_worker = if greeter_mode {None}else{
            OutputConfigurationPersistenceWorker::from_environment().ok()
        };
        let output_configuration_persistence_worker_reactor_token =
            output_configuration_persistence_worker
                .as_ref()
                .map(|worker| {
                    event_loop.register(
                        worker.event_fd(),
                        NativeEventSource::OutputConfigurationPersistenceWorker,
                    )
                })
                .transpose()?;
        let mut xwayland = if greeter_mode {
            let mut config=oblivion_one::xwayland::XwaylandConfig::from_environment();
            config.mode=oblivion_one::xwayland::XwaylandMode::Off;
            config.profile=config.mode.profile();
            XwaylandService::bootstrap_with_config(config)?
        }else{XwaylandService::bootstrap()?};
        xwayland.set_satellite_wayland_display(server.socket_name());
        xwayland.set_cursor_configuration(cursor_manager.desired_configuration().clone());
        let mut xwayland_reactor_tokens = Vec::new();
        sync_xwayland_bootstrap_sources(
            &mut event_loop,
            &mut xwayland,
            &mut xwayland_reactor_tokens,
        )?;
        if xwayland.is_eager() {
            xwayland.handle_listener_readiness(&mut process_supervisor)?;
            sync_xwayland_reactor_sources(
                &mut event_loop,
                &mut xwayland,
                &mut xwayland_reactor_tokens,
            )?;
            if let Some(generation) = xwayland.generation() {
                if let Err(error) = xwayland.probe_displayfd(generation, &mut process_supervisor) {
                    eprintln!(
                        "native XWayland eager displayfd probe contained generation={generation:?}: {error}"
                    );
                }
                sync_xwayland_reactor_sources(
                    &mut event_loop,
                    &mut xwayland,
                    &mut xwayland_reactor_tokens,
                )?;
            }
        }
        let drm_reactor_token =
            event_loop.register(kms.file().as_raw_fd(), NativeEventSource::Drm)?;
        let kms_commit_worker_reactor_token = kms_commit_worker
            .as_ref()
            .map(|worker| {
                event_loop.register(worker.event_fd(), NativeEventSource::KmsCommitWorker)
            })
            .transpose()?;
        let render_worker_reactor_token = scanout
            .render_worker_event_fd()
            .map(|fd| event_loop.register(fd, NativeEventSource::RenderWorker))
            .transpose()?;
        if let Some(session) = seat_session.as_ref() {
            event_loop.register(session.event_fd()?, NativeEventSource::Seat)?;
        }
        if let Some(fd)=server.listener_fd(){
            event_loop.register(fd.as_raw_fd(),NativeEventSource::WaylandListener)?;
        }
        // Sandboxed (security context) connections wake the same accept path.
        if let Some(fd) = server.security_context_wake_fd() {
            event_loop.register(fd.as_raw_fd(), NativeEventSource::WaylandListener)?;
        }
        event_loop.register(
            server.client_dispatch_fd().as_raw_fd(),
            NativeEventSource::WaylandClients,
        )?;
        for (index, fd) in input_devices.event_fds().enumerate() {
            let index = u16::try_from(index)
                .map_err(|_| io::Error::other("too many native input event sources"))?;
            event_loop.register(fd, NativeEventSource::Input(index))?;
        }
        if let Some(fd) = process_supervisor.signal_fd() {
            event_loop.register(fd, NativeEventSource::ChildSignal)?;
        }
        let scheduler_anchor_ns = monotonic_now_ns()?;
        let mut frame_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(
            refresh_interval_ns,
            scheduler_anchor_ns,
        );
        let refresh_interval = Duration::from_nanos(refresh_interval_ns);
        let triple_buffer_policy = AdaptiveTripleBufferPolicy::parse(
            std::env::var("OBLIVION_ONE_TRIPLE_BUFFERING")
                .as_deref()
                .unwrap_or("auto"),
        )
        .map_err(io::Error::other)?;
        let presentation_deadline = PresentationDeadlinePlanner::new(refresh_interval);
        let presentation_timing = KmsPresentationTimingModel::new(
            KmsModeTiming::from_mode(&target.mode, refresh_interval_ns),
            output_generation,
        );
        let cursor_timing =
            crate::native_output::presentation::cursor_timing::CursorTimingDomain::new(
                KmsModeTiming::from_mode(&target.mode, refresh_interval_ns),
                output_generation,
            );
        let scheduled_presentation_target = None;
        let render_journal = AdaptiveRenderJournal::default();
        let adaptive_buffering = AdaptiveBufferingController::new(triple_buffer_policy);
        if let NativeScanoutBackend::AtomicEglGbm(explicit) = &scanout {
            perf.log("native.explicit_output", || {
                vec![
                    NativePerfField::str("scanout_backend", "atomic-egl-gbm-explicit"),
                    NativePerfField::str("output_swapchain", "explicit-atomic-egl-gbm"),
                    NativePerfField::u64("slot_capacity", 3),
                    NativePerfField::str("kms_backend", "atomic"),
                    NativePerfField::bool("surfaceless", true),
                    NativePerfField::str(
                        "format",
                        String::from_utf8_lossy(&explicit.format_modifier.fourcc.to_le_bytes())
                            .to_string(),
                    ),
                    NativePerfField::str(
                        "modifier",
                        format!("{:#x}", explicit.format_modifier.modifier),
                    ),
                    NativePerfField::u64(
                        "plane_count",
                        u64::from(explicit.plane_count().unwrap_or(0)),
                    ),
                    NativePerfField::str("triple_policy", triple_buffer_policy.as_str()),
                    NativePerfField::str("pacing_policy", "deadline-driven"),
                    NativePerfField::str("presentation_clock", "clock-monotonic"),
                    NativePerfField::str("render_journal", "ewma+upper-deviation+p90"),
                ]
            });
        }
        if !matches!(scanout, NativeScanoutBackend::AtomicEglGbm(_))
            && let Some(token) = scanout.pending_page_flip_token()
        {
            frame_scheduler
                .note_async_submission(token, scheduler_anchor_ns)
                .map_err(io::Error::other)?;
        }
        let initial_control_timeout_deadline = control_server.next_deadline_ns();
        let pageflip_timeout_owner: NativePageflipTimeoutOwner = kms_commit_worker_transport.into();
        let initial_wake_plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: scheduler_anchor_ns,
            scheduler_wake_requirement: scheduler_deadline_for_timeout_owner(
                frame_scheduler
                    .page_flip_watchdog_deadline_ns()
                    .map(|at_ns| oblivion_one::native::scheduler::SchedulerWakeDeadline {
                        kind: oblivion_one::native::scheduler::SchedulerWakeDeadlineKind::PageFlipWatchdog,
                        at_ns,
                    }),
                pageflip_timeout_owner,
            )
            .map(NativeSchedulerWakeRequirement::Deadline)
            .unwrap_or_default(),
            explicit_sync_fallback_deadline_ns: acquire_watches.next_fallback_deadline_ns(),
            xwayland_timeout_deadline_ns: xwayland.next_deadline_ns(),
            control_timeout_deadline_ns: initial_control_timeout_deadline
                .filter(|deadline| *deadline > scheduler_anchor_ns),
            surface_pacing_deadline_ns: (!server.has_surface_pacing_readiness_pending())
                .then(|| server.next_surface_pacing_deadline_ns())
                .flatten(),
            astrea_publication: server.has_pending_astrea_toplevel_publication(),
            commit_timing_planning: server.has_pending_commit_timing_planning(),
            control_timeout_pending: initial_control_timeout_deadline
                .is_some_and(|deadline| deadline <= scheduler_anchor_ns),
            ..NativeWakePlanInputs::default()
        });
        let last_rendered_scene_generation = server.scene_render_generation();
        let last_submitted_cursor_epoch = atomic_cursor
            .as_ref()
            .map_or(0, NativeAtomicCursor::desired_epoch);
        let last_primary_presented_at_ns = None;
        let cursor_output_arbitration = NativeCursorOutputArbitration::default();
        server.publish_presented_frame(PresentedFramePublication {
            frame_id: initial_presented_scene.frame_id,
            presentation: &initial_presented_scene.presentation,
            lifecycle: &initial_presented_scene.lifecycle,
            lifecycle_scene: PresentedLifecycleScene::Initial,
            canonical_scene: initial_presented_scene.canonical_scene_evidence.as_ref(),
            window_exits: &initial_presented_scene.window_exit_evidence,
        });
        let scene_history = NativeSceneHistory::new(initial_presented_scene);
        let last_client_cursor_damage = None;
        let last_software_cursor_damage = None;
        let last_client_cursor_path = None;
        let queued_redraw_requested = false;
        let frame_index = 0u64;
        let known_toplevels = server.xdg_toplevels();
        let mut pending_launches = VecDeque::<NativeAppLaunchPerf>::new();
        let mismatched_pageflip_events = 0u64;
        let stale_pageflip_events = 0u64;
        let presentation_cadence = PresentationCadenceMetrics::default();
        let frame_pacing = NativeFramePacing::from_env();
        let last_acquire_ready_at_ns = None;
        let resize_perf = NativeResizePerfState::default();
        let pointer_constraint_backend = NativePointerConstraintBackend::new();
        let xwayland_app_environment = xwayland.normal_app_environment();
        let child_cursor_configuration = cursor_manager.desired_configuration().clone();
        let activation_ready = activation_job.is_some_and(|job| job.finish());
        let clipboard_supervised = !greeter_mode
            && crate::native_output::launch::launch_clipboard_daemon(
                &mut process_supervisor, server.socket_name());
        if !greeter_mode && let Some(command) = external_shell_command()
            && let Some(launch) = launch_native_shell_command_with_xwayland_environment_and_cursor(
                &server,
                &mut process_supervisor,
                command,
                effective_app_gpu_policy,
                NativeLaunchSource::ExternalShell,
                xwayland_app_environment,
                Some(child_cursor_configuration.clone()),
                clipboard_supervised,
                native_wallpaper_ready,
            )
            .map_err(|error| {
                eprintln!("native external shell launch failed: {error}");
                error
            })
            .ok()
            .flatten()
        {
            server.authorize_astrea_shell_pid(launch.pid);
            log_native_app_spawn(perf, &launch);
            pending_launches.push_back(launch);
        }
        if activation_ready && !greeter_mode {
            crate::native_output::launch::launch_startup_portal_refresh(&mut process_supervisor);
        }
        if let Some(socket) = system_action_transport.socket_path() {
            launch_session_executor(&mut process_supervisor, socket);
        }
        if !greeter_mode {
            crate::native_output::launch::launch_lock_agent(&mut process_supervisor,&server);
            crate::native_output::launch::launch_power_daemon(
                &mut process_supervisor, server.socket_name(),
            );
            crate::native_output::launch::launch_session_polkit_agent(
                &mut process_supervisor, server.socket_name(),
            );
        }
        if greeter_mode {
            let argv=startup_app.ok_or_else(||io::Error::other("missing greeter frontend"))?;
            let (program,args)=argv.split_first().ok_or_else(||io::Error::other("missing greeter program"))?;
            use std::os::unix::process::CommandExt;
            let (server_end,client_end)=std::os::unix::net::UnixStream::pair()?;
            let fd=client_end.as_raw_fd();
            let mut cmd=std::process::Command::new(program);
            cmd.args(args).env("WAYLAND_SOCKET",fd.to_string())
                .env("QT_QPA_PLATFORM","wayland")
                .env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY")
                .stdin(std::process::Stdio::null());
            if server.gpu_buffer_protocols_enabled(){
                cmd.env_remove("QT_QUICK_BACKEND").env("QSG_RHI_BACKEND","opengl");
                println!("greeter client renderer: accelerated OpenGL");
            }else{
                cmd.env("QT_QUICK_BACKEND","software").env_remove("QSG_RHI_BACKEND");
                println!("greeter client renderer: software fallback");
            }
            // Both endpoints are CLOEXEC in the parent. Clear only the
            // client's descriptor in the forked child, immediately before exec.
            unsafe{cmd.pre_exec(move||{
                if libc::fcntl(fd,libc::F_SETFD,0)<0 {return Err(io::Error::last_os_error());}
                Ok(())
            });}
            let pid=process_supervisor.spawn(cmd,ProcessOptions::new(ProcessKind::SessionService).with_label("astrea-login"))?;
            drop(client_end);
            if let Err(error)=server.attach_greeter_client(server_end,pid){
                let _=process_supervisor.kill_session_owned_now();
                return Err(error.into());
            }
        } else if let Some(command) = startup_app
            && let Some(launch) = launch_native_shell_command_with_xwayland_environment_and_cursor(
                &server,
                &mut process_supervisor,
                command,
                effective_app_gpu_policy,
                NativeLaunchSource::Startup,
                xwayland_app_environment,
                Some(child_cursor_configuration),
                false,
                false,
            )?
        {
            log_native_app_spawn(perf, &launch);
            pending_launches.push_back(launch);
        }
        let xwayland_environment_materialized = xwayland_app_environment.is_some();
        let cursor_hit_test_baseline = crate::pointer_debug::cursor_responsiveness_trace_enabled()
            .then(|| server.pointer_input_metrics_snapshot());
        let presentation_trace = PresentationTransactionTraceRing::from_env();
        let presentation_trace_writer = if presentation_trace.enabled() {
            std::env::var_os("OBLIVION_ONE_PRESENTATION_TRACE_FILE")
                .map(std::path::PathBuf::from)
                .and_then(|path| {
                    match crate::native_output::presentation::trace_writer::PresentationTraceWriter::start(path, &presentation_trace) {
                        Ok(writer) => Some(writer),
                        Err(error) => {
                            eprintln!("Typhon presentation trace writer unavailable: {error}");
                            None
                        }
                    }
                })
        } else {
            None
        };
        let output_hotplug = super::output_hotplug::NativeOutputHotplug::open(kms.file());
        let vrr_range = super::vrr_cadence::VrrRange::discover(
            output_refresh_rate.refresh_millihz(),
            output_capabilities.edid_vrr_range,
            super::vrr_cadence::VrrRange::override_min_hz_from_environment(),
        );
        let vrr_cadence = super::vrr_cadence::VrrCadenceRecorder::for_scanout(vrr_range, kms.file());
        let greeter_night_shift = if server.greeter_mode() {
            oblivion_one::night_shift::load_greeter().ok().filter(|config| config.enabled)
        } else { None };
        let greeter_night_shift_clock = if greeter_night_shift.is_some() {
            oblivion_one::night_shift::RealtimeTimer::new().and_then(|clock| {
                let token = event_loop.register(clock.fd(), NativeEventSource::NightShiftClock)?;
                Ok((clock, token))
            }).map_err(|error| eprintln!("typhon night shift: realtime clock unavailable: {error}")).ok()
        } else { None };
        let mut runtime = Self {
            server,
            greeter_night_shift,
            greeter_night_shift_deadline_ns: None,
            greeter_night_shift_clock,
            greeter_night_shift_due: true,
            pending_night_shift: None,
            head: super::output_head::OutputHead {
                output_id,
                target,
                kms_backend,
                modern_color: None,
                output_capabilities,
                output_mode_mutation_policy,
                output_configuration_generation: OutputConfigurationGeneration::initial(),
                output_configuration_transactions: OutputConfigurationTransactions::new(),
                pending_output_configuration: None,
                mode_label,
                output_refresh_rate,
                output_epoch,
                scanout: mem::ManuallyDrop::new(scanout),
                cursor_output_arbitration,
                cursor_render_mode,
                presented_planes: initial_presented(atomic_cursor.as_ref()),
                atomic_cursor,
                legacy_cursor,
                output_render_fence_token: None,
                kms_commit_worker,
                kms_commit_worker_reactor_token,
                kms_worker_event_batch: crate::native_output::kms_worker::new_worker_event_batch(),
                render_worker_reactor_token,
                render_worker_admission_stopped: false,
                cursor_gpu_schedule: Default::default(),
                pending_render_worker_identity: None,
                pending_render_worker_context: None,
                pending_render_worker_outer: None,
                pending_render_worker_completion: None,
                pending_render_worker_capture: None,
                capture_wait_since_ns: None,
                ready_bypass_budget: Default::default(),
                pending_dmabuf_release_fence: None,
                output_reconfiguration_rearm_retry_deadline_ns: None,
                kms_commit_worker_policy: requested_worker_policy,
                kms_commit_worker_transport,
                kms_commit_worker_startup,
                worker_quarantine: KmsWorkerQuarantine::default(),
                emergency_quarantined_worker_jobs: Vec::new(),
                submitted_worker_ownership: Vec::new(),
                emergency_quarantined_submitted_ownership: Vec::new(),
                kms_teardown_safety: KmsTeardownSafety::Unproven,
                kms_teardown_safety_established: false,
                scanout_destroyed: false,
                deferred_worker_pageflip: None,
                deferred_worker_completion: None,
                worker_timeout_pending: None,
                cycle_worker_handoff: None,
                forced_shutdown_inflight: None,
                forced_shutdown_pacing_settled: None,
                frame_scheduler,
                wallpaper_next_tick_ns: None,
                #[cfg(feature="wallpaper-runtime")]
                wallpaper_selection_revision:0,
                #[cfg(feature="wallpaper-runtime")]
                wallpaper_policy_state: 0,
                #[cfg(feature="wallpaper-runtime")]
                wallpaper_resume_at_ns: None,
                #[cfg(feature="wallpaper-runtime")]
                wallpaper_selection:None,
                #[cfg(feature = "wallpaper-runtime")]
                wallpaper_pointer_next_ns: None,
                #[cfg(feature = "wallpaper-runtime")]
                wallpaper_visibility: None,
                #[cfg(feature = "wallpaper-runtime")]
                wallpaper_watch: None,
                atomic_commit_arbiter: AtomicCommitArbiter::new(),
                output_transactions: OutputTransactionLedger::new_for_output(output_id),
                confirmed_kms_presentation: ConfirmedKmsPresentationState::default(),
                vrr_cadence,
                presentation_timing,
                cursor_timing,
                presentation_deadline,
                scheduled_presentation_target,
                render_latch_target: None,
                plan_memo: Default::default(),
                render_journal,
                adaptive_buffering,
                triple_buffer_policy,
                pending_proven_deadline_miss: None,
                last_rendered_scene_generation,
                last_direct_candidate_key: None,
                direct_fallback_tracker: None,
                last_refresh_sequence: 0,
                last_submitted_cursor_epoch,
                last_primary_presented_at_ns,
                scene_history,
                last_client_cursor_damage,
                last_software_cursor_damage,
                last_client_cursor_path,
                render_demand_coalesced_count: 0,
                direct_render_retry_deadline_ns: None,
                frame_index,
                mismatched_pageflip_events,
                stale_pageflip_events,
                presentation_cadence,
                frame_pacing,
                last_acquire_ready_at_ns,
                scaled_primary_probe: ScaledPrimaryProbeCache::default(),
            },
            parked_heads: Vec::new(),
            pageflip_inbox: Vec::new(),
            cursor_image,
            cursor_manager,
            perf,
            kms,
            drm_session_generation,
            drm_timestamp_clock,
            presentation_clock,
            frame_renderer,
            input_state,
            cursor_preference,
            cursor_scheduling_policy,
            direct_scanout_preference,
            input_devices,
            pointer_control,
            shortcut_control,
            controller_manager,
            controller_monitor_reactor_token: None,
            controller_device_reactor_tokens: HashMap::new(),
            input_batch: NativeInputBatch::default(),
            input_epoch: NativeInputEpoch::default(),
            seat_session,
            session: NativeSessionLifecycle::default(),
            pending_session_recovery: None,
            display_power: super::display_power::DisplayPower::from_environment(),
            #[cfg(test)]
            native_io_recorder: NativeIoRecorder::default(),
            acquire_notifier,
            acquire_watches,
            parked_acquire_watches: Vec::new(),
            event_loop,
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_discovery: None,
            #[cfg(feature="wallpaper-runtime")]
            wallpaper_discovery_retry_ns:None,
            #[cfg(feature="wallpaper-runtime")]
            wallpaper_status_retry_ns:None,
            dmem_foreground,
            dmabuf_gpu_release_registry: DmabufGpuReleaseRegistry::default(),
            control_server,
            system_action_transport,
            termination: termination
                .take()
                .expect("bootstrap termination journal available"),
            started_at: Instant::now(),
            vrr_policy,
            vrr_policy_source,
            output_vrr_policies: oblivion_one::display_vrr::OutputVrrStore::from_environment().load(),
            xwayland,
            xwayland_reactor_tokens,
            xwayland_reactor_generation: 0,
            xwayland_proxy_selection_sync: xwayland::XwaylandProxySelectionSyncState::default(),
            xwayland_client_identity: None,
            drm_reactor_token: Some(drm_reactor_token),
            gpu_screencopy: Default::default(),
            pending_worker_effect_reload: None,
            cursor_io_worker,
            cursor_io_worker_reactor_token,
            pending_cursor_job: None,
            next_cursor_job_id: 1,
            keyboard_persistence_worker,
            keyboard_persistence_worker_reactor_token,
            pending_keyboard_job: None,
            next_keyboard_job_id: 1,
            output_configuration_persistence_worker,
            output_configuration_persistence_worker_reactor_token,
            pending_output_persistence: None,
            next_output_persistence_job_id: 1,
            output_persistence_unavailable_logged: false,
            output_persistence_compensation_required: false,
            output_persistence_compensation_failed: false,
            effective_app_gpu_policy,
            dmabuf_feedback_compatibility,
            dmabuf_feedback_compat_metrics,
            queued_redraw_requested,
            known_toplevels,
            pending_launches,
            wake_authority: NativeWakeAuthorityMetrics::default(),
            pointer_timing: NativePointerTimingTrace::from_env(),
            cursor_responsiveness:
                super::cursor_responsiveness::NativeCursorResponsivenessTrace::from_env(
                    cursor_hit_test_baseline,
                ),
            resize_perf,
            pointer_constraint_backend,
            process_supervisor,
            astrea_launch_tracker: AstreaLaunchLifecycleTracker::default(),
            shutdown: NativeShutdownLifecycle::new(),
            presentation_trace,
            presentation_trace_writer,
            cursor_reveal_trace: crate::pointer_debug::cursor_presentation_trace_enabled()
                .then(CursorRevealTraceLedger::new),
            timing_scopes: std::collections::BTreeMap::new(),
            render_telemetry: NativeRenderTelemetry::default(),
            slow_cycle_trace: NativeSlowCycleTrace::from_env(),
            busy_loop: super::busy_loop::BusyLoopDetector::default(),
            output_hotplug,
        };
        let finish_result: NativeResult<()> = (|| {
            if xwayland_environment_materialized {
                runtime
                    .resource_efficiency_mut()
                    .record_xwayland_environment_materialization();
            }
            runtime.sync_controller_reactor_sources()?;
            runtime.register_drm_hotplug_source()?;
            #[cfg(feature = "wallpaper-runtime")]
            if !runtime.server.greeter_mode() {runtime.init_wallpaper_discovery();}
            #[cfg(feature = "wallpaper-runtime")]
            if let Some(fd)=crate::egl_renderer::static_wallpaper::fd(){
                runtime.event_loop.register(fd,NativeEventSource::WallpaperDiscovery)?;
            }
            #[cfg(feature = "wallpaper-runtime")]
            if let Some(fd)=crate::egl_renderer::wallpaper::managed::system_policy_wake_fd(){
                runtime.event_loop.register(fd,NativeEventSource::WallpaperDiscovery)?;
            }
            runtime.server.set_app_vrr_rules(oblivion_one::display_vrr::AppVrrStore::from_environment().load());
            runtime.bring_up_secondary_heads(secondary_heads);
            runtime.install_native_wake_plan(initial_wake_plan, scheduler_anchor_ns)?;
            runtime.attach_xwayland_private_client()?;
            runtime.server.arm_login_reveal();
            if runtime.server.login_reveal_active(){runtime.arm_runtime_deadline()?;}
            Ok(())
        })();
        if let Err(error) = finish_result {
            runtime.termination.record_runtime_error(error.as_ref());
            let snapshot = runtime.termination_snapshot();
            runtime.termination.capture_pre_cleanup_snapshot(snapshot);
            runtime.termination.persist_fatal_checkpoint();
            return Err(error);
        }
        runtime.log_output_mode_mutation_exposure();
        Ok(runtime)
    }
    pub(super) fn bootstrap_native(
        config: NativeRuntimeConfig,
        output_mode_mutation_policy: super::output_configuration::OutputModeMutationPolicy,
        termination: &mut Option<NativeTerminationJournal>,
    ) -> NativeResult<Self> {
        let NativeRuntimeConfig {
            mut server,
            app,
            app_gpu_preference,
            prepared_seat,
            activation_job,
        } = config;
        let bootstrap_started = Instant::now();
        let controller_policy=if server.greeter_mode(){ControllerPolicy::Off}else{ControllerPolicy::from_env()?};
        let output_id = server.native_output_id().ok_or_else(|| {
            io::Error::other("native logical output identity allocation exhausted")
        })?;
        let keyboard_store = if server.greeter_mode(){KeyboardConfigurationStore::unavailable(KeyboardPersistenceError::Unavailable)} else {
            KeyboardConfigurationStore::from_environment().unwrap_or_else(KeyboardConfigurationStore::unavailable)
        };
        let (persisted_keyboard_config, keyboard_persistence) =
            keyboard_persistence_snapshot(keyboard_store.read());
        let (keyboard_config, keyboard_source, environment_override_active) =
            KeyboardConfig::select_startup(persisted_keyboard_config).map_err(io::Error::other)?;
        if server.greeter_mode() && keyboard_source != oblivion_one::control_snapshots::KeyboardConfigurationSource::Environment {
            return Err(io::Error::other("greeter requires valid configured system XKB layout").into());
        }
        server
            .initialize_keyboard_state_with_config(
                keyboard_config,
                keyboard_source,
                keyboard_persistence,
                environment_override_active,
            )
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        let perf = NativePerfLogger::from_env();
        let startup_app = (!app.is_empty()).then_some(app);
        let session_probe = NativeSessionProbe::detect();
        let (vrr_policy, vrr_policy_source) = native_vrr_policy_at_startup();
        let seat_session = match prepared_seat {
            Some(seat) => {
                // Keep the pre-activation TakeControl connection. Never open
                // a second controller or fall back to a direct DRM master.
                seat.dispatch()?;
                if !seat.active.get() || seat.disable_pending.get() {
                    return Err(io::Error::other("prepared seat lost activation").into());
                }
                let _ = seat.drain_events();
                println!("native seat: acquired prepared seat0");
                Some(seat)
            }
            None => open_native_seat_session(&session_probe),
        };
        let drm_plan = NativeDrmBackendPlan::choose(NativeDrmBackendChoice {
            preference: NativeDrmBackendPreference::from_env(),
            seat_available: seat_session.is_some(),
        });
        println!("native DRM backend target: {}", drm_plan.primary.as_str());
        let mut retrying_output = false;
        'startup_output: loop {
        if retrying_output {
            // No prepared buffers survive to this boundary.
            std::thread::sleep(Duration::from_millis(100));
        }
        retrying_output = true;
        let bootstrap = NativeOutputBootstrap::discover();
        log_native_runtime_bootstrap(
            &server,
            &bootstrap,
            &session_probe,
            vrr_policy,
            vrr_policy_source,
            startup_app.as_ref(),
            perf,
        );
        let Some(kms_device) = bootstrap.kms_device.as_deref() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "native DRM initialization: no /dev/dri/card* KMS device found",
            )
            .into());
        };
        probe_native_egl_gbm_device(&bootstrap, &perf);
        let kms = NativeDrmDevice::open(drm_plan.clone(), kms_device, seat_session.clone())?;
        println!("native DRM backend active: {}", kms.kind().as_str());
        let drm_session_generation = allocate_native_drm_session_generation();
        let output_epoch = OutputEpochId::initial();
        let output_generation = output_epoch.get();
        let kms_policy = KmsPolicy::parse(std::env::var("OBLIVION_ONE_KMS_MODE").ok().as_deref())?;
        println!("native KMS policy requested: {}", kms_policy.as_str());
        let drm_timestamp_clock = query_drm_timestamp_clock(kms.file().as_fd())?;
        let presentation_clock = match drm_timestamp_clock {
            DrmTimestampClock::Monotonic => PresentationClock::Monotonic,
            DrmTimestampClock::Realtime => PresentationClock::Realtime,
        };
        server.set_presentation_clock(presentation_clock);
        let environment_override = NativeModePreference::from_env_override();
        let persisted_configuration = if environment_override.is_none() {
            let result=if server.greeter_mode(){
                load_greeter_output_configuration()
            }else{
                load_persisted_output_configuration()
            };
            match result {
                Ok(configuration) => configuration,
                Err(_) => {
                    eprintln!(
                        "native KMS: persisted output configuration is invalid or unavailable; using normal mode selection"
                    );
                    None
                }
            }
        } else {
            None
        };
        let mode_preference = environment_override.unwrap_or(NativeModePreference::Auto);
        let selection = wait_for_startup_output(kms.file(), seat_session.as_ref(), || {
            let result = if let Some(preference) = environment_override {
                try_select_kms_target_with_capabilities(kms.file(), preference)?
                    .map(|selection| (selection,native_mode_startup_source(environment_override,false)))
            } else if let Some(configuration) = persisted_configuration.as_ref()
                && let Some(selection) = select_kms_target_with_persisted_configuration(kms.file(),configuration)? {
                Some((selection,native_mode_startup_source(None,true)))
            } else {
                try_select_kms_target_with_capabilities(kms.file(),NativeModePreference::Auto)?
                    .map(|selection| (selection,native_mode_startup_source(None,false)))
            };
            if let Some(selection) = result { return Ok(Some(Some(selection))); }
            // Other-card hotplug is seen on the absolute periodic fallback.
            // Switch only with positive evidence; never oscillate between
            // two cards whose connected outputs are both unusable.
            let inventory = ConnectorInventory::query(kms.file())?;
            if inventory.connected().next().is_none()
                && connected_kms_card().is_some_and(|card| card != kms_device) {
                return Ok(Some(None));
            }
            Ok(None)
        })?;
        let Some((selection,mode_startup_source)) = selection else {
            eprintln!("native KMS: connected output on another card; reselecting DRM device");
            continue 'startup_output;
        };
        if mode_startup_source == NativeModeStartupSource::NormalSelection && persisted_configuration.is_some() {
            eprintln!("native KMS: persisted output identity or mode did not resolve; using normal mode selection");
        }
        println!("native output startup mode source: {mode_startup_source:?}");
        let mut target = selection.target;
        // Only retry known topology loss before KMS has accepted ownership.
        // Permission, device loss, renderer failure and ambiguous commit
        // errors retain their original fatal diagnostics.
        macro_rules! initial_kms_attempt {
            ($operation:expr) => {{
                match $operation {
                    Ok(value) => value,
                    Err(error) if startup_topology_rejection(&error)
                        && startup_connector_unavailable(kms.file(),target.connector_id) => {
                        eprintln!("native KMS: topology changed during startup; retiring prepared resources: {error}");
                        continue 'startup_output;
                    }
                    Err(error) => return Err(error.into()),
                }
            }};
        }

        super::virtual_resolution::apply_virtual_resolution_from_env(
            kms.file(),
            kms_policy,
            &mut target,
        );
        // A stale profile must not override the color depth of a fallback
        // connector/mode. This matters for login on different monitors.
        let requested_color_depth = if mode_startup_source==NativeModeStartupSource::Persisted {
            persisted_configuration.as_ref().map(|configuration|configuration.color_depth()).unwrap_or_default()
        }else{Default::default()};
        let mut output_capabilities = selection.capabilities;
        let selected_sysfs_connector = selected_connector_for_kms_target(
            bootstrap.kms_device.as_deref(),
            Path::new("/sys/class/drm"),
            target.connector_id,
            &output_capabilities.connector_name,
        );
        output_capabilities.qualify_sysfs_connector(selected_sysfs_connector.as_ref());
        let physical_size = output_capabilities
            .physical_size_mm
            .as_ref()
            .map(|size| format!("{}x{} mm", size.width_mm, size.height_mm))
            .unwrap_or_else(|| String::from("unknown physical size"));
        println!(
            "selected KMS output: {} ({}; {} available mode(s))",
            output_capabilities.connector_name,
            physical_size,
            output_capabilities.modes.len()
        );
        println!(
            "selected output sysfs VRR capability: {}",
            output_capabilities
                .sysfs_vrr_capable
                .map(|capable| if capable {
                    "supported"
                } else {
                    "not supported"
                })
                .unwrap_or("unknown")
        );
        let output_refresh_rate = super::super::output::output_refresh_rate_for_mode(&target.mode);
        let refresh_hz = output_refresh_rate.rounded_hz();
        let refresh_interval_ns = output_refresh_rate.interval_ns();
        let mode_label = format!("{}x{}@{}", target.width, target.height, refresh_hz);
        println!(
            "native scanout target: connector {}, crtc {}, {}x{}@{}Hz ({})",
            target.connector_id,
            target.crtc_id,
            target.width,
            target.height,
            target.mode.vrefresh,
            mode_preference.as_str()
        );
        // Plan every other connected connector as a head; the runtime drives
        // them once the primary is up.
        let secondary_heads = match plan_secondary_heads(kms.file(), &target) {
            Ok(plan) => {
                for head in &plan.secondaries {
                    let secondary = &head.selection.target;
                    println!(
                        "native output head plan: {} connector {} crtc {} {}x{}@{}Hz at ({}, {})",
                        head.selection.capabilities.connector_name,
                        secondary.connector_id,
                        secondary.crtc_id,
                        secondary.width,
                        secondary.height,
                        secondary.mode.vrefresh,
                        head.position.0,
                        head.position.1,
                    );
                }
                for connector in &plan.unplanned {
                    println!(
                        "native output head plan: {} left without a head ({})",
                        connector.connector_name, connector.reason
                    );
                }
                if super::secondary_head::secondary_heads_enabled() {
                    plan.secondaries
                } else {
                    println!("native output head plan: secondary heads disabled");
                    Vec::new()
                }
            }
            Err(error) => {
                eprintln!("native output head plan failed: {error}");
                Vec::new()
            }
        };
        perf.log("native.kms", || {
            vec![
                NativePerfField::u64("connector", u64::from(target.connector_id)),
                NativePerfField::u64("crtc", u64::from(target.crtc_id)),
                NativePerfField::str("mode", mode_label.clone()),
                NativePerfField::str("policy", mode_preference.as_str()),
                NativePerfField::str("output", output_capabilities.connector_name.clone()),
                NativePerfField::str(
                    "output_vrr_sysfs",
                    output_capabilities
                        .sysfs_vrr_capable
                        .map(|capable| {
                            if capable {
                                "supported"
                            } else {
                                "not_supported"
                            }
                        })
                        .unwrap_or("unknown"),
                ),
                NativePerfField::str("presentation_clock", drm_timestamp_clock.as_str()),
            ]
        });
        println!(
            "native frame scheduler: {} Hz target, {} us absolute interval",
            refresh_hz,
            refresh_interval_ns / 1_000
        );
        server.set_output_physical_size_mm(
            output_capabilities
                .physical_size_mm
                .as_ref()
                .map(|size| (size.width_mm, size.height_mm)),
        );
        server.set_output_mode(target.width, target.height, output_refresh_rate);
        let cursor_store = if server.greeter_mode() {
            CursorConfigurationStore::unavailable(oblivion_one::cursor_persistence::CursorPersistenceError::Missing)
        }else{CursorConfigurationStore::from_environment().unwrap_or_else(CursorConfigurationStore::unavailable)};
        let cursor_manager =
            CursorThemeManager::startup(cursor_store, Box::new(SystemCursorThemeLoader));
        let cursor_image = cursor_manager.active_image();
        install_shared_compositor_cursor(cursor_image.clone());
        let scanout_preference = NativeScanoutPreference::from_env();
        let scanout_plan = NativeScanoutPlan::choose(NativeScanoutChoice {
            preference: scanout_preference,
            gbm_available: session_probe.plan.dependencies.gbm_available,
            egl_available: session_probe.plan.dependencies.egl_available,
            page_flip_available: true,
        });
        println!(
            "native scanout backend target: {}",
            scanout_plan.primary.as_str()
        );
        let scanout_target = scanout_plan.primary.as_str();
        let initial_renderer_generation = server.trusted_effect_registry().current();
        let connector_id = ConnectorId::new(target.connector_id)
            .ok_or_else(|| io::Error::other("selected connector ID is zero"))?;
        let crtc_id = CrtcId::new(target.crtc_id)
            .ok_or_else(|| io::Error::other("selected CRTC ID is zero"))?;
        let (startup_plan, mut scanout) = if scanout_plan.primary
            == NativeScanoutKind::AtomicEglGbmExplicit
        {
            if kms_policy == KmsPolicy::Legacy
                && scanout_preference != NativeScanoutPreference::Auto
            {
                return Err(
                    io::Error::other("explicit Atomic scanout cannot use Legacy KMS").into(),
                );
            }
            let discovery_result = if kms_policy == KmsPolicy::Legacy {
                Err(AtomicKmsError::new(
                    AtomicKmsErrorKind::Unsupported,
                    "Atomic discovery skipped for Legacy KMS",
                ))
            } else {
                KmsBackendSelection::discover_atomic_pipeline(
                    kms.file().as_fd(),
                    connector_id,
                    crtc_id,
                    u32::from_le_bytes(*b"XR24"),
                )
                .or_else(|error| {
                    if error.kind != AtomicKmsErrorKind::NoCompatiblePrimaryPlane {
                        return Err(error);
                    }
                    KmsBackendSelection::discover_atomic_pipeline(
                        kms.file().as_fd(),
                        connector_id,
                        crtc_id,
                        u32::from_le_bytes(*b"AR24"),
                    )
                })
            };
            match discovery_result {
                Err(error) if startup_topology_rejection(&error)
                    && startup_connector_unavailable(kms.file(),target.connector_id) => {
                    eprintln!("native KMS: connector vanished during discovery: {error}");
                    continue 'startup_output;
                }
                Ok(discovery) => {
                    // Explicit diagnostics only. Never enable the modern
                    // capability on the seat-managed production FD.
                    if std::env::var_os("TYPHON_KMS_COLOR_PIPELINE").as_deref()==Some(std::ffi::OsStr::new("probe")) {
                        use oblivion_one::native::kms::color_pipeline::PlaneColorPipelines;
                        match PlaneColorPipelines::probe_for_live_device(kms.file(),kms_device,discovery.pipeline.plane) {
                            Ok(inventory)=>eprintln!("native color pipeline probe: plane={} chains={} rejected={} active=legacy",
                                inventory.plane.get(),inventory.pipelines.len(),inventory.rejected_roots.len()),
                            Err(error)=>eprintln!("native color pipeline probe unavailable: {error}; active=legacy"),
                        }
                    }
                    if std::env::var_os("TYPHON_KMS_COLOR_PIPELINE").as_deref()==Some(std::ffi::OsStr::new("qualify")) {
                        use oblivion_one::native::kms::color_pipeline::PlaneColorPipelines;
                        let format=discovery.plane_scanout_formats.iter().find(|format|format.fourcc==u32::from_le_bytes(*b"XR24"))
                            .map_or(u32::from_le_bytes(*b"AR24"),|format|format.fourcc);
                        match PlaneColorPipelines::qualify_for_live_device(kms.file(),kms_device,discovery.pipeline.plane,connector_id,crtc_id,format,output_id){
                            Ok(())=>eprintln!("native color identity TEST_ONLY accepted on isolated FD; active=legacy"),
                            Err(error)=>eprintln!("native color identity qualification blocked: {error}; active=legacy"),
                        }
                    }
                    if !discovery.optional.in_fence_fd {
                        return Err(io::Error::other(
                            "explicit Atomic EGL/GBM requires primary-plane IN_FENCE_FD",
                        )
                        .into());
                    }
                    let explicit = AtomicEglGbmScanout::create_unattached_pool(
                        kms.file(),
                        &discovery,
                        target.width,
                        target.height,
                        output_epoch,
                        drm_session_generation,
                        1,
                        output_id,
                        requested_color_depth,
                        std::sync::Arc::clone(&initial_renderer_generation),
                        cursor_image.clone(),
                    )?;
                    let startup_plan = build_native_kms_startup_plan(
                        kms_policy,
                        NativeScanoutKind::AtomicEglGbmExplicit,
                        Ok(discovery),
                    )?;
                    (
                        startup_plan,
                        NativeScanoutBackend::from_atomic_explicit(explicit),
                    )
                }
                Err(error)
                    if kms_policy == KmsPolicy::Legacy
                        || (kms_policy == KmsPolicy::Auto
                            && scanout_preference == NativeScanoutPreference::Auto) =>
                {
                    eprintln!(
                        "native KMS: explicit Atomic discovery failed ({error}); trying compatibility scanout"
                    );
                    let fallback_plan =
                        scanout_plan.after_failed(NativeScanoutKind::AtomicEglGbmExplicit);
                    let scanout = NativeScanoutBackend::open(
                        fallback_plan,
                        kms.file(),
                        target.width,
                        target.height,
                        output_generation,
                    )?;
                    let discovery = if kms_policy == KmsPolicy::Legacy {
                        Err(AtomicKmsError::new(
                            AtomicKmsErrorKind::Unsupported,
                            "Atomic discovery skipped for Legacy KMS",
                        ))
                    } else {
                        KmsBackendSelection::discover_atomic_pipeline(
                            kms.file().as_fd(),
                            connector_id,
                            crtc_id,
                            scanout.scanout_format(),
                        )
                    };
                    let startup_plan =
                        build_native_kms_startup_plan(kms_policy, scanout.kind(), discovery)?;
                    (startup_plan, scanout)
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            let scanout = NativeScanoutBackend::open(
                scanout_plan.clone(),
                kms.file(),
                target.width,
                target.height,
                output_generation,
            )?;
            let discovery = if kms_policy == KmsPolicy::Legacy {
                Err(AtomicKmsError::new(
                    AtomicKmsErrorKind::Unsupported,
                    "Atomic discovery skipped for Legacy KMS",
                ))
            } else {
                KmsBackendSelection::discover_atomic_pipeline(
                    kms.file().as_fd(),
                    connector_id,
                    crtc_id,
                    scanout.scanout_format(),
                )
            };
            let startup_plan =
                build_native_kms_startup_plan(kms_policy, scanout.kind(), discovery)?;
            (startup_plan, scanout)
        };
        target.color_depth = scanout.output_color_depth();
        println!(
            "native output color depth: requested={} effective={}",
            requested_color_depth.bits(),
            target.color_depth.bits()
        );
        publish_scanout_runtime_capabilities(&mut server, &scanout);
        if !scanout.render_worker_active() {
            scanout.publish_material_effect_generation(&initial_renderer_generation);
        }
        let atomic_discovery = match &startup_plan {
            NativeKmsStartupPlan::Atomic { discovery } => Some(discovery.as_ref()),
            NativeKmsStartupPlan::Legacy { .. } => None,
        };
        match super::reload_initial_trusted_effects_from_disk(&mut scanout, &mut server) {
            Ok(Some(snapshot)) => println!(
                "trusted effects: loaded {} generation={} effects={}",
                snapshot.manifest_path, snapshot.generation, snapshot.effect_count
            ),
            Ok(None) => {}
            Err(error) => eprintln!(
                "trusted effects: manifest rejected; retaining previous generation: {error}"
            ),
        }
        perf.log("native.backend", || {
            vec![
                NativePerfField::str("drm", kms.kind().as_str()),
                NativePerfField::str("scanout", scanout.kind().as_str()),
                NativePerfField::str("scanout_target", scanout_target),
                NativePerfField::str("mode", mode_label.clone()),
                NativePerfField::u64("refresh_hz", u64::from(refresh_hz)),
                NativePerfField::u64("refresh_interval_ns", refresh_interval_ns),
            ]
        });
        let mut frame_renderer = NativeFrameRenderer::with_cursor_image(cursor_image.clone());
        let repeat_configuration = server
            .keyboard_configuration_snapshot()
            .map_err(|error| io::Error::other(format!("{error:?}")))?
            .configuration;
        let mut input_state = NativeInputState::new_with_repeat_config(
            target.width,
            target.height,
            KeyboardRepeatConfig::new(
                repeat_configuration.repeat_rate,
                repeat_configuration.repeat_delay,
            ),
        );
        if server.greeter_mode() {input_state.enable_greeter_mode();} else {input_state.hot_corners=HotCorners::load();}
        let initial_cursor_visible =
            resolve_native_cursor_for_server(&server, &input_state).visible;
        let cursor_preference = NativeCursorPreference::from_env();
        let cursor_scheduling_policy = NativeCursorSchedulingPolicy::from_env();
        let direct_scanout_preference = NativeDirectScanoutPreference::from_env();
        println!(
            "native cursor backend target: {}",
            cursor_preference.as_str()
        );
        let mut pre_kms_atomic_cursor = None;
        let mut pre_kms_legacy_cursor = None;
        if cursor_preference != NativeCursorPreference::Software {
            if let Some(discovery) = atomic_discovery.as_ref() {
                if let Some(plane) = discovery.cursor_plane.clone() {
                    match NativeAtomicCursor::create(
                        kms.file(),
                        plane,
                        discovery.cursor_width,
                        discovery.cursor_height,
                        output_generation,
                        CursorOutputIdentity::new(
                            output_id,
                            target.crtc_id,
                            target.width,
                            target.height,
                        ),
                        cursor_image.clone(),
                    ) {
                        Ok(mut cursor) => {
                            let (x, y) = input_state.cursor_position();
                            cursor.set_position(x, y);
                            cursor.set_visible(initial_cursor_visible);
                            println!(
                                "atomic cursor: framebuffer allocated id={} backing=dumb",
                                cursor.desired().framebuffer_id.unwrap_or(0)
                            );
                            pre_kms_atomic_cursor = Some(cursor);
                        }
                        Err(error) if cursor_preference == NativeCursorPreference::Hardware => {
                            return Err(error.into());
                        }
                        Err(error) => {
                            eprintln!(
                                "native cursor: Atomic hardware cursor unavailable: {error}; using software"
                            );
                            perf.log("native.cursor", || {
                                vec![
                                    NativePerfField::str("backend", "software"),
                                    NativePerfField::str("policy", cursor_preference.as_str()),
                                    NativePerfField::str("fallback", "create_failed"),
                                    NativePerfField::str("error", error.to_string()),
                                ]
                            });
                        }
                    }
                } else if cursor_preference == NativeCursorPreference::Hardware {
                    return Err(io::Error::other(
                        "Atomic hardware cursor requested but no compatible cursor plane was discovered",
                    )
                    .into());
                }
            } else if atomic_discovery.is_none() {
                match NativeLegacyHardwareCursor::create(kms.file(), target.crtc_id, &cursor_image)
                {
                    Ok(cursor) => pre_kms_legacy_cursor = Some(cursor),
                    Err(error) if cursor_preference == NativeCursorPreference::Hardware => {
                        return Err(error.into());
                    }
                    Err(error) => eprintln!(
                        "native cursor: legacy hardware cursor unavailable: {error}; using software"
                    ),
                }
            }
        }
        let effective_kms_kind = if atomic_discovery.is_some() {
            KmsBackendKind::Atomic
        } else {
            KmsBackendKind::Legacy
        };
        let cursor_owner = decide_native_cursor_owner(
            effective_kms_kind,
            cursor_preference,
            pre_kms_atomic_cursor.is_some() || pre_kms_legacy_cursor.is_some(),
        )
        .map_err(io::Error::other)?;
        debug_assert!(matches!(
            (effective_kms_kind, cursor_owner),
            (
                KmsBackendKind::Atomic,
                NativeCursorOwnerPlan::AtomicHardware
            ) | (
                KmsBackendKind::Legacy,
                NativeCursorOwnerPlan::LegacyHardware
            ) | (_, NativeCursorOwnerPlan::Software)
        ));
        if !scanout.render_worker_active() {
            scanout.set_cursor_image(cursor_image.clone());
        }
        let cursor_render_mode =
            if pre_kms_atomic_cursor.is_some() || pre_kms_legacy_cursor.is_some() {
                NativeCursorRenderMode::Hardware
            } else {
                NativeCursorRenderMode::Software
            };
        let input_plan = NativeInputBackendPlan::choose(NativeInputBackendChoice {
            preference: NativeInputBackendPreference::from_env(),
            libseat_available: seat_session.is_some(),
            libinput_available: session_probe.plan.dependencies.libinput_available,
            raw_evdev_available: session_probe.raw_input_device.is_some(),
        });
        println!(
            "native input backend target: {}",
            input_plan.primary.as_str()
        );
        // Recover a durable pending lock before any initial desktop frame.
        if !server.greeter_mode()
            && crate::greeter_session::desktop_lock_intent().is_some_and(|intent| intent.pending())
        {
            server.begin_local_session_lock();
        }
        server.prepare_login_zoom();
        let initial_damage = NativeOutputDamage::full_output(target.width, target.height);
        let mut initial_resolved_scene =
            Some(ResolvedNativeFrameScene::from_server(&server).into_owned());
        let initial_cursor_state = pre_kms_atomic_cursor.as_ref().and_then(|cursor| {
            effective_atomic_cursor_state(cursor, cursor_render_mode, initial_cursor_visible)
                .kms_state()
                .cloned()
        });
        let mut initial_atomic_parts = None;
        let mut initial_surface_damage = None;
        let mut initial_frozen_render_frame = None;
        let initial_paint = if let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut scanout {
            let slot = explicit.initial_slot();
            let framebuffer = explicit.framebuffer(slot)?;
            initial_kms_attempt!(KmsBackendSelection::test_atomic_modeset_from_discovery_with_cursor(
                kms.file().as_fd(),
                atomic_discovery
                    .as_ref()
                    .expect("explicit scanout retains Atomic discovery"),
                target.mode,
                target.width,
                target.height,
                framebuffer,
                initial_cursor_state.as_ref(),
            ));
            // Diagnostic only: does the device accept primary + overlay?
            // Never fatal and never committed.
            if let Some(discovery) = atomic_discovery.as_ref() {
                let outcome = super::overlay_probe::probe_overlay_plane(
                    kms.file(),
                    discovery,
                    &target,
                    framebuffer,
                    initial_cursor_state.as_ref(),
                );
                println!("native overlay planes: {}", outcome.describe());
            }
            let initial_surface_ids = initial_resolved_scene
                .as_ref()
                .expect("initial resolved scene is present before Atomic rendering")
                .surface_ids()
                .collect::<Vec<_>>();
            let software_cursor_commit = cursor_render_mode
                .is_software()
                .then(|| server.client_cursor_render_state())
                .flatten()
                .map(|client_cursor| {
                    (
                        client_cursor.surface.surface_id,
                        client_cursor.surface.commit_sequence,
                    )
                });
            let hardware_cursor_commit = (cursor_render_mode == NativeCursorRenderMode::Hardware)
                .then_some(pre_kms_atomic_cursor.as_ref())
                .flatten()
                .and_then(NativeAtomicCursor::client_source_key)
                .map(|source_key| {
                    (
                        source_key.surface_id,
                        oblivion_one::compositor::SurfaceCommitSequence(source_key.commit_sequence),
                    )
                });
            let exact_cursor_commit = software_cursor_commit.or(hardware_cursor_commit);
            initial_surface_damage = Some(
                server.capture_surface_damage_presentation_for_surface_ids_and_commit(
                    initial_surface_ids,
                    exact_cursor_commit,
                ),
            );
            if let Some((surface_id, _)) = exact_cursor_commit
                && initial_surface_damage
                    .as_ref()
                    .is_some_and(|surface_damage| surface_damage.contains_surface_id(surface_id))
            {
                server.note_client_cursor_surface_sample(software_cursor_commit.is_none());
            }
            let initial_scene = initial_resolved_scene
                .take()
                .expect("initial resolved scene is transferred into the frozen frame");
            let frozen_initial = FrozenNativeRenderFrame::freeze(
                target.width,
                target.height,
                initial_scene,
                &server,
                &input_state,
                cursor_render_mode,
                Some(initial_damage.as_renderer_damage(target.width, target.height)),
            );
            let initial_render_target = explicit.render_target_request(slot)?;
            let (initial_outcome, frozen_initial) =
                explicit.render_initial_frame(initial_render_target, 0, frozen_initial)?;
            let parts = match initial_outcome {
                AtomicSlotRenderOutcome::Rendered(parts) => *parts,
                AtomicSlotRenderOutcome::Skipped { slot, reason, .. } => {
                    explicit.swapchain_mut()?.cancel_render_before_gpu(slot)?;
                    return Err(io::Error::other(format!(
                        "native initial modeset frame skipped: {reason:?}"
                    ))
                    .into());
                }
                AtomicSlotRenderOutcome::LifecycleFallback { fallbacks, .. } => {
                    return Err(io::Error::other(format!(
                        "native initial modeset lifecycle fallback: {fallbacks:?}"
                    ))
                    .into());
                }
            };
            let stats =
                parts.paint_stats(explicit.format_modifier.fourcc, target.width, target.height);
            let lifecycle =
                oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot::qualified_from_sample(
                    &frozen_initial.scene.lifecycle,
                    &parts.lifecycle_evidence,
                );
            initial_atomic_parts = Some(parts);
            initial_frozen_render_frame = Some(frozen_initial);
            NativePaintOutcome::Rendered { stats, lifecycle }
        } else {
            match scanout.paint_server_frame(
                &mut frame_renderer,
                initial_resolved_scene.as_ref().expect(
                    "initial resolved scene is present for synchronous compatibility painting",
                ),
                &server,
                &input_state,
                cursor_render_mode,
                &initial_damage,
            ) {
                Ok(paint) => paint,
                Err(error)
                    if scanout.kind() == NativeScanoutKind::NativeEglGbmOpaqueCompatibility
                        && scanout_preference
                            != NativeScanoutPreference::NativeEglGbmOpaqueCompatibility
                        && app_gpu_preference != CompositorAppGpuPreference::Accelerated =>
                {
                    let fallback_plan = scanout_plan.after_failed(scanout.kind());
                    if fallback_plan.primary == NativeScanoutKind::Unavailable {
                        return Err(error.into());
                    }
                    eprintln!(
                        "native scanout: initial native EGL/GBM paint failed: {error}; trying {} fallback",
                        fallback_plan.primary.as_str()
                    );
                    perf.log("native.backend_fallback", || {
                        vec![
                            NativePerfField::str(
                                "failed",
                                NativeScanoutKind::NativeEglGbmOpaqueCompatibility.as_str(),
                            ),
                            NativePerfField::str("fallback", fallback_plan.primary.as_str()),
                            NativePerfField::str("error", error.to_string()),
                        ]
                    });
                    drop(scanout);
                    scanout = NativeScanoutBackend::open(
                        fallback_plan,
                        kms.file(),
                        target.width,
                        target.height,
                        output_generation,
                    )?;
                    let effect_generation = server.trusted_effect_registry().current();
                    scanout
                        .publish_effect_registry_generation((*effect_generation).clone())
                        .map_err(io::Error::other)?;
                    publish_scanout_runtime_capabilities(&mut server, &scanout);
                    scanout.paint_server_frame(
                        &mut frame_renderer,
                        initial_resolved_scene.as_ref().expect(
                            "initial resolved scene is retained for compatibility fallback",
                        ),
                        &server,
                        &input_state,
                        cursor_render_mode,
                        &initial_damage,
                    )?
                }
                Err(error) => return Err(error.into()),
            }
        };
        let initial_lifecycle_snapshot = match &initial_paint {
            NativePaintOutcome::Rendered { lifecycle, .. } => lifecycle.clone(),
            NativePaintOutcome::Skipped(_) => {
                return Err(io::Error::other("native initial scanout unexpectedly skipped").into());
            }
            NativePaintOutcome::LifecycleFallback { fallbacks, .. } => {
                return Err(io::Error::other(format!(
                    "native initial scanout lifecycle fallback: {fallbacks:?}"
                ))
                .into());
            }
        };
        let initial_paint_stats = initial_paint.require_rendered("initial native scanout")?;
        let initial_scene_for_snapshot = initial_frozen_render_frame
            .as_ref()
            .map(|frozen| &frozen.scene)
            .or_else(|| initial_resolved_scene.as_ref())
            .expect("initial resolved scene remains owned through scene publication");
        #[rustfmt::skip] let mut initial_presented_scene = NativeFrameSceneSnapshot::from_resolved_frame_scene(output_id, 0, initial_scene_for_snapshot, NativeCursorDamageBounds::default());
        initial_presented_scene.lifecycle = initial_lifecycle_snapshot;
        drop(initial_frozen_render_frame);
        drop(initial_resolved_scene);
        println!("native scanout backend active: {}", scanout.kind().as_str());
        let effective_app_gpu_policy =
            resolve_native_app_gpu_policy(app_gpu_preference, scanout.kind())?;
        println!("native app GPU preference: {}", app_gpu_preference.as_str());
        println!(
            "native app GPU policy effective: {}",
            effective_app_gpu_policy.as_str()
        );
        println!(
            "native app GPU policy reason: active_scanout={}",
            scanout.kind().metric_name()
        );
        perf.log("native.app_gpu_policy", || {
            vec![
                NativePerfField::str("preference", app_gpu_preference.as_str()),
                NativePerfField::str("effective", effective_app_gpu_policy.as_str()),
                NativePerfField::str("active_scanout", scanout.kind().metric_name()),
                NativePerfField::bool(
                    "gpu_buffer_protocols",
                    server.gpu_buffer_protocols_enabled(),
                ),
            ]
        });
        perf.log("native.frame", || {
            let mut fields = initial_paint_stats.fields();
            fields.extend(initial_damage.fields());
            fields.extend([
                NativePerfField::str("phase", "initial"),
                NativePerfField::str("mode", mode_label.clone()),
                NativePerfField::str("cursor", cursor_render_mode.as_str()),
                NativePerfField::usize("surfaces", server.renderable_surfaces().len()),
                NativePerfField::u64("render_generation", server.render_generation()),
                NativePerfField::str("render_cause", server.render_generation_cause().as_str()),
            ]);
            fields
        });
        let native_wallpaper_ready = initial_atomic_parts.as_ref()
            .is_some_and(|p| p.stats.native_static_background);
        // The driver may have lost the sink during EGL initialization.
        // A cached inventory check is cheap and avoids submitting a known
        // stale connector; TEST_ONLY remains the final hardware authority.
        if startup_connector_unavailable(kms.file(),target.connector_id) {
            eprintln!("native KMS: physical output disappeared before initial modeset; retrying");
            continue 'startup_output;
        }
        // Stage the color baseline before the first real atomic modeset, on
        // the very same DRM file that owns the framebuffer and CRTC. Test it
        // first so a driver rejecting an optional CTM cannot prevent login.
        let mut startup_display_color = None;
        if let Some(discovery) = atomic_discovery.filter(|d| d.pipeline.crtc_props.ctm.is_some()) {
            startup_display_color = super::display_whitepoint::StartupDisplayColor::prepare(
                kms.file().as_fd(), server.greeter_mode(),
            );
            if startup_display_color.is_some() {
                let framebuffer = if let NativeScanoutBackend::AtomicEglGbm(explicit) = &scanout {
                    explicit.framebuffer(initial_atomic_parts.as_ref().expect("initial atomic frame").slot)?
                } else {
                    FramebufferId::new(scanout.fb_id()).ok_or_else(|| io::Error::other("initial scanout framebuffer ID is zero"))?
                };
                if let Err(error) = KmsBackendSelection::test_atomic_modeset_from_discovery_with_cursor(
                    kms.file().as_fd(), discovery, target.mode, target.width, target.height,
                    framebuffer, initial_cursor_state.as_ref(),
                ) {
                    eprintln!("typhon display color: startup CTM TEST_ONLY rejected; continuing without it: {error}");
                    drop(startup_display_color.take());
                }
            }
        }
        let kms_backend = match startup_plan {
            NativeKmsStartupPlan::Atomic { discovery } => {
                if let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut scanout {
                    let mut parts = initial_atomic_parts
                        .take()
                        .expect("explicit initial render produced frame ownership");
                    let initial_framebuffer = explicit.framebuffer(parts.slot)?;
                    let submission_fence = parts.render_fence.take_submission_fd()?;
                    let backend =
                        initial_kms_attempt!(KmsBackendSelection::initialize_atomic_from_discovery_with_fence_and_cursor(
                            kms.file().as_fd(),
                            kms_policy,
                            *discovery,
                            target.mode,
                            target.width,
                            target.height,
                            initial_framebuffer,
                            submission_fence,
                            initial_cursor_state.as_ref(),
                        ));
                    explicit.promote_initial_presented(parts.slot, parts.scene_commit)?;
                    if let Some(surface_damage) = initial_surface_damage.take() {
                        server.commit_surface_damage_presented(surface_damage);
                    }
                    backend
                } else {
                    let initial_framebuffer =
                        FramebufferId::new(scanout.fb_id()).ok_or_else(|| {
                            io::Error::other("initial scanout framebuffer ID is zero")
                        })?;
                    initial_kms_attempt!(KmsBackendSelection::initialize_atomic_from_discovery_with_cursor(
                        kms.file().as_fd(),
                        kms_policy,
                        *discovery,
                        target.mode,
                        target.width,
                        target.height,
                        initial_framebuffer,
                        initial_cursor_state.as_ref(),
                    ))
                }
            }
            NativeKmsStartupPlan::Legacy {
                atomic_fallback_reason,
            } => {
                let initial_framebuffer = FramebufferId::new(scanout.fb_id())
                    .ok_or_else(|| io::Error::other("initial scanout framebuffer ID is zero"))?;
                KmsBackendSelection::initialize_legacy(
                    kms.file().as_fd(),
                    kms_policy,
                    atomic_fallback_reason,
                    connector_id,
                    crtc_id,
                    target.mode,
                    initial_framebuffer,
                )?
            }
        };
        if let Some(saturation) = startup_display_color.take() {
            saturation.adopt();
        }
        drop(startup_display_color);
        let native_syncobj_device = scanout
            .dmabuf_main_device_path()
            .and_then(|path| OpenOptions::new().read(true).write(true).open(path).ok())
            .and_then(|file| match DrmSyncobjDevice::from_active_drm_file(&file) {
                Ok(device) => Some(device),
                Err(error) => {
                    eprintln!(
                        "native explicit sync unavailable on selected dmabuf device: {error}"
                    );
                    None
                }
            });
        let native_syncobj_identity = native_syncobj_device
            .as_ref()
            .and_then(|device| device.device_identity().ok());
        server.set_native_syncobj_device(native_syncobj_device);
        let native_gpu_capabilities = scanout.supports_gpu_buffer_protocols().then(|| {
            native_gpu_protocol_capabilities(&bootstrap, &scanout, native_syncobj_identity)
        });
        let dmabuf_feedback_compatibility = native_dmabuf_feedback_compatibility(
            &bootstrap,
            &scanout,
            native_gpu_capabilities.as_ref(),
        );
        println!("{}", dmabuf_feedback_compatibility.startup_diagnostic());
        println!(
            "{}",
            scanout.dmabuf_kms_preferred_state().startup_diagnostic()
        );
        let mut dmabuf_feedback_compat_metrics = DmabufFeedbackCompatibilityMetrics::default();
        dmabuf_feedback_compat_metrics.observe(&dmabuf_feedback_compatibility);
        apply_native_scanout_feedback(
            &mut server,
            &scanout,
            dmabuf_feedback_compatibility.target_device_override(),
        );
        if let Some(capabilities) = native_gpu_capabilities {
            for diagnostic in capabilities.diagnostics() {
                println!(
                    "native GPU protocol: {:?} enabled={} reason={}",
                    diagnostic.global, diagnostic.enabled, diagnostic.reason
                );
            }
            let window_capture_formats = if matches!(
                &scanout,
                crate::native_output::scanout::NativeScanoutBackend::AtomicEglGbm(_)
            ) {
                scanout
                    .dmabuf_feedback()
                    .formats()
                    .iter()
                    .filter(|format| {
                        matches!(format.format.as_fourcc(), 0x34325258 | 0x34325241)
                            && format.modifier
                                != oblivion_one::render_backend::buffer::DrmModifier::INVALID
                    })
                    .map(|format| {
                        oblivion_one::compositor::gpu_protocol_capabilities::GpuFormat::new(
                            format.format.as_fourcc(),
                            format.modifier.0,
                        )
                    })
                    .filter(|format| capabilities.dmabuf_formats().contains(format))
                    .collect()
            } else {
                Vec::new()
            };
            server.enable_gpu_buffer_protocols_with_capabilities(capabilities);
            server.set_window_capture_dmabuf_formats(window_capture_formats);
        }
        if let Some(cursor) = pre_kms_atomic_cursor.as_mut() {
            cursor.mark_initial_submitted(initial_cursor_state.as_ref());
        }
        println!(
            "native KMS backend active: {}",
            kms_backend.effective_kind().as_str()
        );
        if let Some(reason) = &kms_backend.fallback_reason {
            eprintln!("native KMS: atomic startup unavailable, using legacy: {reason}");
        }
        perf.log("native.kms_backend", || {
            let mut fields = vec![
                NativePerfField::str("requested", kms_policy.as_str()),
                NativePerfField::str("effective", kms_backend.effective_kind().as_str()),
                NativePerfField::u64("connector", u64::from(target.connector_id)),
                NativePerfField::u64("crtc", u64::from(target.crtc_id)),
                NativePerfField::str("mode", mode_label.clone()),
                NativePerfField::str(
                    "scanout_format",
                    native_visual_label(scanout.scanout_format()),
                ),
            ];
            if let Some(reason) = &kms_backend.fallback_reason {
                fields.push(NativePerfField::str("fallback_reason", reason.to_string()));
            }
            if let Some(atomic) = kms_backend.atomic() {
                fields.extend([
                    NativePerfField::u64(
                        "primary_plane",
                        u64::from(atomic.discovery().pipeline.plane.get()),
                    ),
                    NativePerfField::u64("mode_blob", u64::from(atomic.mode_blob_id().get())),
                    NativePerfField::usize(
                        "initial_property_count",
                        atomic.initial_property_count(),
                    ),
                    NativePerfField::u64("test_only_us", atomic.test_only_us()),
                    NativePerfField::u64("initial_commit_us", atomic.initial_commit_us()),
                    NativePerfField::u64(
                        "plane_possible_crtcs",
                        u64::from(atomic.discovery().plane_possible_crtcs),
                    ),
                    NativePerfField::usize(
                        "plane_format_count",
                        atomic.discovery().plane_formats.len(),
                    ),
                    NativePerfField::bool("vrr_property", atomic.discovery().optional.vrr_enabled),
                    NativePerfField::bool("in_fence_fd", atomic.discovery().optional.in_fence_fd),
                    NativePerfField::bool(
                        "out_fence_ptr",
                        atomic.discovery().optional.out_fence_ptr,
                    ),
                    NativePerfField::bool(
                        "fb_damage_clips",
                        atomic.discovery().optional.framebuffer_damage_clips,
                    ),
                ]);
            }
            fields
        });
        let vrr_range = super::vrr_cadence::VrrRange::discover(
            output_refresh_rate.refresh_millihz(),
            output_capabilities.edid_vrr_range,
            super::vrr_cadence::VrrRange::override_min_hz_from_environment(),
        );
        perf.log("native.vrr_capability", || {
            vec![
                NativePerfField::str("configured_policy", vrr_policy.as_str()),
                NativePerfField::str(
                    "selected_output",
                    output_capabilities.connector_name.clone(),
                ),
                NativePerfField::bool(
                    "drm_connector_capable",
                    kms_backend.atomic_connector_vrr_capable(),
                ),
                NativePerfField::bool(
                    "crtc_vrr_property_available",
                    kms_backend.atomic_crtc_vrr_property_available(),
                ),
                NativePerfField::bool("atomic_vrr_capable", kms_backend.atomic_vrr_capable()),
                NativePerfField::u64("vrr_min_hz", vrr_range.min_hz.map_or(0, u64::from)),
                NativePerfField::u64("vrr_max_millihz", u64::from(vrr_range.max_millihz)),
                NativePerfField::str("vrr_range_source", vrr_range.source.as_str()),
                NativePerfField::str("effective_mode", "vsync"),
                NativePerfField::str(
                    "vrr_blocker",
                    if kms_backend.atomic_vrr_capable() {
                        "initial_fixed_refresh_baseline"
                    } else {
                        "atomic_capability_unavailable"
                    },
                ),
                NativePerfField::str("async_blocker", "not_requested_at_bootstrap"),
                NativePerfField::str("submitted_mode", "vsync"),
                NativePerfField::str("pageflip_confirmed_mode", "unconfirmed"),
                NativePerfField::u64("output_generation", output_generation),
            ]
        });
        eprintln!("typhon startup: phase=kms_committed elapsed_ms={} native_wallpaper_ready={native_wallpaper_ready}",bootstrap_started.elapsed().as_millis());
        return Self::finish_bootstrap(
            NativeRuntimeBootstrapTail {
                secondary_heads,
                server,
                output_id,
                keyboard_store,
                cursor_image,
                cursor_manager,
                perf,
                kms,
                kms_backend,
                target,
                output_capabilities,
                mode_label,
                output_refresh_rate,
                drm_session_generation,
                output_epoch,
                drm_timestamp_clock,
                presentation_clock,
                scanout,
                frame_renderer,
                input_state,
                cursor_preference,
                cursor_scheduling_policy,
                direct_scanout_preference,
                pre_kms_atomic_cursor,
                pre_kms_legacy_cursor,
                cursor_render_mode,
                input_plan,
                controller_policy,
                seat_session,
                startup_app,
                effective_app_gpu_policy,
                dmabuf_feedback_compatibility,
                dmabuf_feedback_compat_metrics,
                vrr_policy,
                vrr_policy_source,
                initial_presented_scene,
                activation_job,
                native_wallpaper_ready,
            },
            output_mode_mutation_policy,
            termination,
        );
        }
    }
}
fn native_dmabuf_feedback_compatibility(
    bootstrap: &NativeOutputBootstrap,
    scanout: &NativeScanoutBackend,
    capabilities: Option<&GpuProtocolCapabilities>,
) -> DmabufFeedbackCompatibility {
    let main_device_path = scanout.dmabuf_main_device_path().map(PathBuf::from);
    let primary_node = bootstrap.kms_device.as_deref().and_then(DrmNode::from_path);
    let render_node = main_device_path.as_deref().and_then(DrmNode::from_path);
    let same_physical_gpu = primary_node
        .as_ref()
        .zip(render_node.as_ref())
        .map(|(primary, render)| drm_nodes_share_physical_device(primary, render));
    let default_feedback_tranche_count = capabilities.map_or(1, |capabilities| {
        native_dmabuf_feedback_tranche_count(scanout, capabilities)
    });
    resolve_dmabuf_feedback_policy(DmabufFeedbackPolicyInput {
        requested: NvidiaEglWayland2CompatPolicy::from_env(),
        egl_vendor: scanout.dmabuf_egl_vendor().unwrap_or("unknown"),
        main_device: scanout.dmabuf_main_device(),
        main_device_path: main_device_path.as_deref(),
        scanout_target_device: scanout.dmabuf_scanout_target_device(),
        scanout_target_path: bootstrap.kms_device.as_deref(),
        same_physical_gpu,
        dmabuf_version: capabilities.map_or(0, |capabilities| {
            capabilities.dmabuf_version().wayland_version()
        }),
        default_feedback_tranche_count,
        surface_feedback_policy: "dynamic-per-surface-scanout",
    })
}

fn native_dmabuf_feedback_tranche_count(
    scanout: &NativeScanoutBackend,
    capabilities: &GpuProtocolCapabilities,
) -> usize {
    let feedback = scanout.dmabuf_feedback();
    let Some(scanout_capabilities) = scanout.dmabuf_scanout_capabilities() else {
        return 1;
    };
    let has_scanout_format = scanout_capabilities.formats.iter().any(|format| {
        capabilities
            .dmabuf_formats()
            .iter()
            .any(|allowed| allowed.fourcc == format.format && allowed.modifier == format.modifier)
    });
    let has_render_format = feedback.formats().iter().any(|format| {
        capabilities.dmabuf_formats().iter().any(|allowed| {
            allowed.fourcc == format.format.as_fourcc() && allowed.modifier == format.modifier.0
        })
    });
    if has_scanout_format && has_render_format {
        2
    } else {
        1
    }
}

fn native_gpu_protocol_capabilities(
    bootstrap: &NativeOutputBootstrap,
    scanout: &NativeScanoutBackend,
    syncobj_device: Option<u64>,
) -> GpuProtocolCapabilities {
    let feedback = scanout.dmabuf_feedback();
    let importer_formats = feedback
        .formats()
        .iter()
        .chain(feedback.scanout_formats().iter())
        .map(|format| GpuFormat::new(format.format.as_fourcc(), format.modifier.0))
        .fold(Vec::new(), |mut formats, format| {
            if !formats.contains(&format) {
                formats.push(format);
            }
            formats
        });
    let feedback_format_table = feedback
        .format_table_formats()
        .iter()
        .map(|format| GpuFormat::new(format.format.as_fourcc(), format.modifier.0))
        .collect::<Vec<_>>();
    let render_node_path = scanout
        .dmabuf_main_device_path()
        .map(std::path::PathBuf::from)
        .or_else(|| bootstrap.render_device.clone());
    let render_node = inspect_render_node(render_node_path.as_deref());
    let dmabuf_device = scanout.dmabuf_main_device().or_else(|| {
        render_node_path
            .as_deref()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|metadata| metadata.rdev())
    });
    let kms_device = bootstrap
        .kms_device
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    let feedback_tranches_valid = !feedback.formats().is_empty()
        && scanout
            .dmabuf_main_device()
            .is_some_and(|device| device != 0)
        && feedback
            .formats()
            .iter()
            .all(|format| feedback.format_table_formats().contains(format))
        && feedback
            .scanout_formats()
            .iter()
            .all(|format| feedback.format_table_formats().contains(format));
    let prime = render_node
        .path
        .as_deref()
        .and_then(|path| OpenOptions::new().read(true).write(true).open(path).ok())
        .and_then(|file| {
            drm_ffi::get_capability(file.as_fd(), u64::from(drm_sys::DRM_CAP_PRIME)).ok()
        })
        .is_some_and(|capability| {
            let required = u64::from(drm_sys::DRM_PRIME_CAP_IMPORT | drm_sys::DRM_PRIME_CAP_EXPORT);
            capability.value & required == required
        });
    GpuProtocolCapabilities::from_probe(GpuProtocolProbe {
        kms_device,
        dmabuf_device,
        render_node,
        importer_formats,
        feedback_format_table,
        feedback_main_device: scanout.dmabuf_main_device(),
        feedback_tranches_valid,
        feedback_has_modifiers: feedback.format_table_formats().iter().any(|format| {
            format.modifier != oblivion_one::render_backend::buffer::DrmModifier::INVALID
        }),
        basic_import_valid: scanout.supports_gpu_buffer_protocols()
            && !feedback.formats().is_empty(),
        syncobj_device,
        syncobj_timeline_create: syncobj_device.is_some(),
        syncobj_timeline_import: syncobj_device.is_some(),
        wl_drm_prime: prime,
        wl_drm_magic_authentication: false,
    })
}
