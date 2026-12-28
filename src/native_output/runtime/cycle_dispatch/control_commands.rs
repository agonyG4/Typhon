use super::*;

impl NativeRuntime {
    pub(super) fn dispatch_control_command(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        request: ControlRequest,
    ) -> Option<ControlResponse> {
        let power_command = matches!(
            ControlCommand::parse(&request.command),
            Some(ControlCommand::DisplayPowerGet | ControlCommand::DisplayPowerSet)
        );
        if self.display_power.off() && !power_command {
            return Some(ControlResponse::failure(
                request.id,
                ControlError::new(
                    ControlErrorCode::Internal,
                    "display power recovery in progress",
                )
                .with_detail("display_power_off"),
            ));
        }
        let Some(command) = ControlCommand::parse(&request.command) else {
            return Some(ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::InvalidCommand, "unknown control command"),
            ));
        };
        if power_command {
            return Some(self.dispatch_display_power(command, request));
        }
        if command.is_agent() {
            let now_ns = match monotonic_now_ns() {
                Ok(now_ns) => now_ns,
                Err(error) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, error.to_string()),
                    ));
                }
            };
            let response =
                self.server
                    .dispatch_agent_control(request.id, command, request.args, now_ns);
            // Waking or releasing a window changes what has to be drawn.
            if !matches!(
                command,
                ControlCommand::AgentStatus
                    | ControlCommand::AgentWindows
                    | ControlCommand::AgentAllow
            ) {
                self.queued_redraw_requested = true;
            }
            return Some(response);
        }
        if command == ControlCommand::WindowMove {
            let (response, moved) = self
                .server
                .dispatch_window_move_control(request.id, request.args);
            if moved {
                self.queued_redraw_requested = true;
            }
            return Some(response);
        }
        if command == ControlCommand::WindowsRouse {
            let response = match monotonic_now_ns() {
                Ok(now_ns) => {
                    self.queued_redraw_requested = true;
                    self.server
                        .dispatch_windows_rouse_control(request.id, request.args, now_ns)
                }
                Err(error) => ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::Internal, error.to_string()),
                ),
            };
            return Some(response);
        }
        if command == ControlCommand::WindowDecorationPolicySet {
            let (response, visual_changed, window_is_x11) = self
                .server
                .dispatch_window_decoration_policy_control(request.id, request.args);
            if visual_changed {
                self.queued_redraw_requested = true;
                if window_is_x11 {
                    match self.dispatch_xwayland_scene_batch() {
                        Ok(repaint_requested) => {
                            self.queued_redraw_requested |= repaint_requested;
                        }
                        Err(error) => {
                            return Some(ControlResponse::failure(
                                request.id,
                                ControlError::new(
                                    ControlErrorCode::Internal,
                                    "failed to configure X11 window decoration frame",
                                )
                                .with_detail(format!("{error:?}")),
                            ));
                        }
                    }
                }
            }
            return Some(response);
        }
        if command == ControlCommand::OutputsConfigure {
            return self.dispatch_output_configure(token, request.id, request.args);
        }
        if matches!(
            command,
            ControlCommand::OutputsConfigureConfirm | ControlCommand::OutputsConfigureRevert
        ) {
            return self.dispatch_output_transaction_command(
                token,
                request.id,
                command,
                request.args,
            );
        }
        if matches!(
            command,
            ControlCommand::KeyboardLayoutGet
                | ControlCommand::KeyboardLayoutNext
                | ControlCommand::KeyboardLayoutPrevious
                | ControlCommand::KeyboardLayoutSet
        ) {
            return Some(dispatch_keyboard_layout_command(
                &mut self.server,
                command,
                request,
            ));
        }
        if command == ControlCommand::KeyboardConfigurationGet {
            if serde_json::from_value::<EmptyKeyboardLayoutArgs>(request.args).is_err() {
                return Some(keyboard_configuration_argument_failure(request.id));
            }
            return Some(self.keyboard_configuration_snapshot_response(request.id));
        }
        if command == ControlCommand::KeyboardConfigurationSet {
            let args = match serde_json::from_value::<KeyboardConfigurationSetArgs>(request.args) {
                Ok(args) => args,
                Err(_) => return Some(keyboard_configuration_argument_failure(request.id)),
            };
            return self.queue_keyboard_configuration(token, request.id, args.into_config());
        }
        if matches!(
            command,
            ControlCommand::PresentationPolicyGet | ControlCommand::PresentationPolicySet
        ) {
            return Some(self.dispatch_presentation_policy_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::DisplayWhitepointGet | ControlCommand::DisplayWhitepointSet
        ) {
            return Some(self.dispatch_display_whitepoint_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::DisplayNightShiftGet | ControlCommand::DisplayNightShiftSet
        ) {
            return self.dispatch_or_defer_night_shift(token, command, request);
        }
        if matches!(
            command,
            ControlCommand::DisplaySaturationGet | ControlCommand::DisplaySaturationSet
        ) {
            return Some(self.dispatch_display_saturation_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::DisplayVrrGet | ControlCommand::DisplayVrrSet
        ) {
            return Some(self.dispatch_display_vrr_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::PresentationTraceStart | ControlCommand::PresentationTraceStop
        ) {
            return Some(self.dispatch_presentation_trace_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::PointerConfigurationGet | ControlCommand::PointerConfigurationSet
        ) {
            return Some(self.dispatch_pointer_configuration(command, request));
        }
        if matches!(
            command,
            ControlCommand::ShortcutsGet
                | ControlCommand::ShortcutsSet
                | ControlCommand::ShortcutsReset
                | ControlCommand::ShortcutsRecord
                | ControlCommand::ShortcutsCustomSet
                | ControlCommand::ShortcutsCustomRemove
        ) {
            return Some(self.dispatch_shortcuts(command, request));
        }
        if command == ControlCommand::AnimationConfigurationGet {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "animation.config.get takes no arguments",
                    ),
                ));
            }
            return Some(
                match serde_json::to_value(self.server.animation_control_snapshot()) {
                    Ok(result) => ControlResponse::success(request.id, result),
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, "animation snapshot failed"),
                    ),
                },
            );
        }
        if command == ControlCommand::AnimationConfigurationSet {
            let args = match serde_json::from_value::<AnimationConfigurationSetArgs>(request.args) {
                Ok(args) => args,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid animation configuration",
                        ),
                    ));
                }
            };
            let document = oblivion_one::animation_control::AnimationConfigurationDocument {
                version: args.version,
                enabled: args.enabled,
                animate_maximized_window_open: args.animate_maximized_window_open,
                slide_wallpaper: args.slide_wallpaper,
                click_wallpaper_reveals_desktop: args.click_wallpaper_reveals_desktop,
                follow_moved_window: args.follow_moved_window,
                multiple_special_workspaces: args.multiple_special_workspaces,
                window_slide_back: args.window_slide_back,
                fullscreen_workspace: args.fullscreen_workspace,
                cursor_shake: args.cursor_shake,
                preset: args.preset,
                speed: args.speed,
                overrides: args.overrides,
                slot_speeds: args.slot_speeds,
            };
            let configuration =
                match oblivion_one::animation_control::AnimationConfiguration::from_document(
                    document,
                ) {
                    Ok(configuration) => configuration,
                    Err(error) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::InvalidArgument,
                                "invalid animation configuration",
                            )
                            .with_detail(error.to_string()),
                        ));
                    }
                };
            return Some(
                match self.server.set_animation_configuration(configuration) {
                    Ok(snapshot) => match serde_json::to_value(snapshot) {
                        Ok(result) => ControlResponse::success(request.id, result),
                        Err(_) => ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::Internal,
                                "animation snapshot failed",
                            ),
                        ),
                    },
                    Err(error) => ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "animation configuration was not saved",
                        )
                        .with_detail(error.to_string()),
                    ),
                },
            );
        }
        if matches!(
            command,
            ControlCommand::WindowShadowGet | ControlCommand::WindowShadowSet
        ) {
            use oblivion_one::window_shadows::{
                WindowShadowSetError, set_window_shadow_configuration, window_shadow_snapshot,
            };

            let result = if command == ControlCommand::WindowShadowGet {
                serde_json::from_value::<EmptyCursorArgs>(request.args)
                    .map(|_| window_shadow_snapshot())
                    .map_err(|_| WindowShadowSetError::Invalid)
            } else {
                serde_json::from_value(request.args)
                    .map_err(|_| WindowShadowSetError::Invalid)
                    .and_then(set_window_shadow_configuration)
                    .inspect(|_| self.queued_redraw_requested = true)
            };
            return Some(match result {
                Ok(snapshot) => ControlResponse::success(request.id, serde_json::json!(snapshot)),
                Err(error) => {
                    let error = match error {
                        WindowShadowSetError::Invalid => ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid window shadow configuration",
                        ),
                        WindowShadowSetError::Locked => ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "window shadows are disabled by the environment",
                        ),
                        WindowShadowSetError::Persistence(error) => ControlError::new(
                            ControlErrorCode::Internal,
                            "could not save window shadow configuration",
                        )
                        .with_detail(format!("{error:?}")),
                    };
                    ControlResponse::failure(request.id, error)
                }
            });
        }
        if command == ControlCommand::MaterialConfigurationGet {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "material.config.get takes no arguments",
                    ),
                ));
            }
            return Some(material_snapshot_response(
                request.id,
                self.server.material_snapshot(),
            ));
        }
        if command == ControlCommand::MaterialConfigurationSet {
            let configuration = match serde_json::from_value::<
                oblivion_one::material::MaterialConfiguration,
            >(request.args)
            {
                Ok(configuration) => configuration,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid material configuration",
                        ),
                    ));
                }
            };
            if self.pending_worker_effect_reload.is_some() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::Internal,
                        "trusted effect registry reload is in flight",
                    )
                    .with_detail("effect_reload_busy"),
                ));
            }
            match self.server.set_material_configuration(configuration) {
                Ok(snapshot) => {
                    let generation = self.server.trusted_effect_registry().current();
                    self.head
                        .scanout
                        .publish_material_effect_generation(&generation);
                    self.queued_redraw_requested = true;
                    return Some(material_snapshot_response(request.id, snapshot));
                }
                Err(error) => return Some(material_set_failure_response(request.id, error)),
            }
        }
        if matches!(
            command,
            ControlCommand::MaterialProgramCatalogGet | ControlCommand::MaterialProgramGet
        ) {
            if !material_program_get_args_are_empty(request.args) {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "material program get commands take no arguments",
                    ),
                ));
            }
            return Some(if command == ControlCommand::MaterialProgramCatalogGet {
                material_program_catalog_response(
                    request.id,
                    self.server.material_program_catalog_snapshot(),
                )
            } else {
                material_program_selection_response(
                    request.id,
                    self.server.material_program_selection_snapshot(),
                )
            });
        }
        if command == ControlCommand::MaterialProgramStateGet {
            if !material_program_get_args_are_empty(request.args) {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "material.program.state.get takes no arguments",
                    ),
                ));
            }
            return Some(
                match serde_json::to_value(self.server.material_program_state_snapshot()) {
                    Ok(result) => ControlResponse::success(request.id, result),
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "material program state snapshot failed",
                        ),
                    ),
                },
            );
        }
        if command == ControlCommand::MaterialProgramDescribe {
            let arguments = match serde_json::from_value::<
                oblivion_one::material_program::MaterialProgramNameArguments,
            >(request.args)
            {
                Ok(arguments) => arguments,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid material program description arguments",
                        ),
                    ));
                }
            };
            return Some(
                match self
                    .server
                    .material_program_description_snapshot(&arguments.name)
                {
                    Ok(snapshot) => match serde_json::to_value(snapshot) {
                        Ok(result) => ControlResponse::success(request.id, result),
                        Err(_) => ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::Internal,
                                "material program description failed",
                            ),
                        ),
                    },
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "material program is invalid or unavailable",
                        ),
                    ),
                },
            );
        }
        if command == ControlCommand::MaterialProgramSet {
            let configuration = match serde_json::from_value::<
                oblivion_one::material_program::MaterialProgramConfiguration,
            >(request.args)
            {
                Ok(configuration) => configuration,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid material program configuration",
                        ),
                    ));
                }
            };
            return Some(
                match self
                    .server
                    .set_material_program_configuration(configuration)
                {
                    Ok(update) => {
                        if update.changed {
                            self.queued_redraw_requested = true;
                        }
                        material_program_selection_response(request.id, update.snapshot)
                    }
                    Err(error) => material_program_set_failure_response(request.id, error),
                },
            );
        }
        if command == ControlCommand::MaterialProgramParametersSet {
            let configuration = match serde_json::from_value::<
                oblivion_one::material_program::MaterialProgramParameterConfiguration,
            >(request.args)
            {
                Ok(configuration) => configuration,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid material program parameter configuration",
                        ),
                    ));
                }
            };
            return Some(
                match self
                    .server
                    .set_material_program_parameter_configuration(configuration)
                {
                    Ok(update) => {
                        if update.changed {
                            self.queued_redraw_requested = true;
                        }
                        match serde_json::to_value(update.snapshot) {
                            Ok(result) => ControlResponse::success(request.id, result),
                            Err(_) => ControlResponse::failure(
                                request.id,
                                ControlError::new(
                                    ControlErrorCode::Internal,
                                    "material program parameter snapshot failed",
                                ),
                            ),
                        }
                    }
                    Err(error) => {
                        material_program_parameter_set_failure_response(request.id, error)
                    }
                },
            );
        }
        if command == ControlCommand::EffectsPlannerSet {
            let policy = serde_json::from_value::<EffectsPlannerArgs>(request.args)
                .ok()
                .map(|args| {
                    oblivion_one::effects::parse_effect_demand_planner_policy(Some(&args.planner))
                })
                .filter(|parsed| !parsed.unknown_value);
            let Some(parsed) = policy else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "effects planner must be legacy or regional",
                    ),
                ));
            };
            oblivion_one::effects::set_effect_demand_planner_policy(parsed.policy);
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({"planner": parsed.policy.as_str()}),
            ));
        }
        if command == ControlCommand::EffectsPasses {
            let Ok(args) = serde_json::from_value::<EffectsPassesArgs>(request.args) else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "effects passes takes an optional passes number (0 = default)",
                    ),
                ));
            };
            if let Some(passes) = args.passes {
                if self.pending_worker_effect_reload.is_some() {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "trusted effect registry reload is in flight",
                        )
                        .with_detail("effect_reload_busy"),
                    ));
                }
                // The depth is a material override: persist it and republish
                // the material so the builtin program is rebuilt at the new depth.
                let mut configuration = self.server.material_snapshot().configuration;
                configuration.overrides.blur_passes = (passes != 0).then_some(passes);
                match self.server.set_material_configuration(configuration) {
                    Ok(_) => {
                        let generation = self.server.trusted_effect_registry().current();
                        self.head
                            .scanout
                            .publish_material_effect_generation(&generation);
                        self.queued_redraw_requested = true;
                    }
                    Err(error) => {
                        return Some(material_set_failure_response(request.id, error));
                    }
                }
            }
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({
                    "passes": self.server.material_snapshot().effective.blur_passes,
                    "defaultPasses": oblivion_one::effects::BUILTIN_MATERIAL_BLUR_PASSES,
                }),
            ));
        }
        #[cfg(feature = "wallpaper-runtime")]
        if command == ControlCommand::WallpaperColorSet {
            let Ok(value) = serde_json::from_value::<
                crate::egl_renderer::wallpaper_color::Adjustment,
            >(request.args) else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "Invalid wallpaper color adjustment",
                    ),
                ));
            };
            if !value.valid() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "Wallpaper color adjustment out of range",
                    ),
                ));
            }
            if crate::egl_renderer::wallpaper_color::set(value) {
                self.queued_redraw_requested = true;
            }
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!(value),
            ));
        }
        #[cfg(feature = "wallpaper-runtime")]
        if command == ControlCommand::WallframeSnapshot {
            if let Ok(args) = serde_json::from_value::<WallframeSnapshotArgs>(request.args.clone())
            {
                if args.preview {
                    let path = std::path::PathBuf::from(args.path);
                    if !crate::egl_renderer::wallpaper::preview::valid_path(&path) {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::InvalidArgument,
                                "Preview requires a private runtime BMP path",
                            ),
                        ));
                    }
                    let active =
                        crate::egl_renderer::wallpaper::preview::request(path.clone(), args.stop);
                    self.queued_redraw_requested = true;
                    return Some(ControlResponse::success(
                        request.id,
                        serde_json::json!({"active":active,"path":path.to_string_lossy()}),
                    ));
                }
            }
            let parsed = serde_json::from_value::<WallframeSnapshotArgs>(request.args).ok();
            let output_id = parsed.as_ref().and_then(|args| args.output_id);
            let path = parsed
                .map(|args| std::path::PathBuf::from(args.path))
                .filter(|path| {
                    path.is_absolute()
                        && path.extension().is_some_and(|ext| ext == "png")
                        && path.parent().is_some_and(std::path::Path::is_dir)
                });
            let Some(path) = path else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "wallframe snapshot takes an absolute .png path in an existing directory",
                    ),
                ));
            };
            let active = crate::egl_renderer::wallpaper::request_snapshot(path.clone(), output_id);
            self.queued_redraw_requested = true;
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({ "active": active, "path": path.to_string_lossy() }),
            ));
        }
        if command == ControlCommand::EffectsRetained {
            let Ok(args) = serde_json::from_value::<EffectsRetainedArgs>(request.args) else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "effects retained takes an optional enabled boolean",
                    ),
                ));
            };
            if let Some(enabled) = args.enabled {
                crate::egl_renderer::set_retained_effect_outputs_enabled(enabled);
            }
            if let Some(frames) = args.trace {
                crate::egl_renderer::set_scene_trace_probe(args.probe);
                crate::egl_renderer::set_scene_trace_probe_size(args.probe_size);
                crate::egl_renderer::set_exec_trace_requested(args.exec.unwrap_or(false));
                crate::egl_renderer::set_scene_trace_frames(frames);
            }
            if let Some(full) = args.full_repaint {
                crate::egl_renderer::set_force_full_repaint(full);
            }
            if let Some(enabled) = args.checkpoint {
                crate::egl_renderer::set_checkpoint_cache_enabled(enabled);
                self.queued_redraw_requested = true;
            }
            if let Some(enabled) = args.fusion {
                crate::egl_renderer::set_terminal_fusion_allowed(enabled);
                self.queued_redraw_requested = true;
            }
            if let Some(enabled) = args.coverage {
                crate::egl_renderer::set_effect_coverage_enabled(enabled);
                self.queued_redraw_requested = true;
            }
            if let Some(shared) = args.shared {
                crate::egl_renderer::set_shared_backdrops_enabled(shared);
                self.queued_redraw_requested = true;
            }
            if let Some(early) = args.early_release {
                crate::egl_renderer::set_dmabuf_release_at_last_use(early);
            }
            let (enabled, graphs, hits, candidates) =
                crate::egl_renderer::retained_effect_output_counters();
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({
                    "enabled": enabled,
                    "graphs": graphs,
                    "hits": hits,
                    "candidates": candidates,
                    "passCounters": crate::egl_renderer::effect_pass_counters_json(),
                }),
            ));
        }
        if command == ControlCommand::GpuMemoryPressure {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Args {
                level: crate::gpu_residency::GpuMemoryPressure,
            }
            let Ok(args) = serde_json::from_value::<Args>(request.args) else {
                return Some(ControlResponse::failure(request.id,
                    ControlError::new(ControlErrorCode::InvalidArgument, "invalid GPU memory pressure level")));
            };
            let mut accepted = self.session.permits_output() && self.shutdown.is_running();
            let mut rearm = false;
            if accepted {
                let now = std::time::Instant::now();
                // All heads share the single-GPU telemetry. Do not swap head
                // context or request a repaint just to deliver metadata.
                for head in std::iter::once(&mut self.head).chain(self.parked_heads.iter_mut()) {
                    if head.scanout_destroyed {
                        continue;
                    }
                    if head.render_worker_admission_stopped {
                        accepted = false;
                        continue;
                    }
                    let worker = head.scanout.render_worker_active();
                    let delivered = head.scanout.set_gpu_memory_pressure(args.level, now);
                    accepted &= delivered;
                    rearm |= delivered && !worker;
                }
            }
            if rearm {
                if let Err(error) = self.arm_runtime_deadline() {
                    return Some(ControlResponse::failure(request.id,
                        ControlError::new(ControlErrorCode::Internal, format!("{error:?}"))));
                }
            }
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({"accepted": accepted}),
            ));
        }
        if command == ControlCommand::EffectsReload {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "effects reload takes no arguments",
                    ),
                ));
            }
            if self.head.scanout.render_worker_active() {
                if self.head.render_worker_admission_stopped
                    || !self.render_auxiliary_window(
                        super::super::scene_liveness::RenderAuxiliaryClass::EffectReload,
                        monotonic_now_ns().unwrap_or(u64::MAX),
                        false,
                    )
                    || !super::super::render_worker::effect_reload_admission_available(
                        true,
                        self.head.scanout.render_worker_busy(),
                        self.pending_worker_effect_reload.is_some(),
                    )
                {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "render worker is busy; effect reload was not admitted",
                        )
                        .with_detail("effect_reload_busy"),
                    ));
                }
                let job_id = match super::super::render_worker::next_render_worker_job_id() {
                    Ok(job_id) => job_id,
                    Err(error) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(ControlErrorCode::Internal, error.to_string()),
                        ));
                    }
                };
                let previous_generation = self.server.trusted_effect_registry().current();
                match self
                    .head
                    .scanout
                    .dispatch_render_worker_effect_reload(job_id, previous_generation)
                {
                    Ok(Some(control_epoch)) => {
                        self.pending_worker_effect_reload =
                            Some(super::super::render_worker::PendingWorkerEffectReload {
                                job_id,
                                control_epoch,
                                token,
                                request_id: request.id,
                            });
                        return None;
                    }
                    Ok(None) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::Internal,
                                "render worker rejected effect reload admission",
                            )
                            .with_detail("effect_reload_busy"),
                        ));
                    }
                    Err(error) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(ControlErrorCode::Internal, error.to_string()),
                        ));
                    }
                }
            }
            let snapshot = match super::super::reload_trusted_effects_from_disk(
                &mut self.head.scanout,
                &mut self.server,
            ) {
                Ok(Some(snapshot)) => {
                    super::super::request_trusted_effect_reload_redraw(
                        &mut self.queued_redraw_requested,
                    );
                    snapshot
                }
                Ok(None) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "trusted effects manifest is not present",
                        ),
                    ));
                }
                Err(error) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, error),
                    ));
                }
            };
            return Some(
                match serde_json::to_value::<TrustedEffectsReloadSnapshot>(snapshot) {
                    Ok(result) => ControlResponse::success(request.id, result),
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "effect reload snapshot failed",
                        ),
                    ),
                },
            );
        }
        if matches!(
            command,
            ControlCommand::CornersGet | ControlCommand::CornersSet
        ) {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct CornersSetArgs {
                radius: f32,
            }
            if command == ControlCommand::CornersSet {
                let args = match serde_json::from_value::<CornersSetArgs>(request.args) {
                    Ok(args) if args.radius.is_finite() && args.radius >= 0.0 => args,
                    _ => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::InvalidArgument,
                                "corners set requires a non-negative finite radius",
                            ),
                        ));
                    }
                };
                let radius = self.server.set_window_corner_radius(args.radius);
                let mut config = oblivion_one::window_corners::WindowCornerConfig::default();
                config.radius = radius;
                if let Err(error) = config.save() {
                    eprintln!("oblivion-one compositor: {error}");
                }
                self.queued_redraw_requested = true;
            } else if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "corners get takes no arguments",
                    ),
                ));
            }
            return Some(
                match serde_json::to_value(oblivion_one::control_snapshots::WindowCornersSnapshot {
                    radius: self.server.window_corner_radius(),
                    max_radius: oblivion_one::window_corners::MAX_WINDOW_CORNER_RADIUS,
                }) {
                    Ok(result) => ControlResponse::success(request.id, result),
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, "corner snapshot failed"),
                    ),
                },
            );
        }
        if matches!(
            command,
            ControlCommand::BlurStatus | ControlCommand::BlurReload
        ) {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "blur command takes no arguments",
                    ),
                ));
            }
            let snapshot = if command == ControlCommand::BlurStatus {
                Ok(self.server.blur_policy_snapshot())
            } else {
                self.server.reload_blur_policy()
            };
            let snapshot = match snapshot {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, error),
                    ));
                }
            };
            if command == ControlCommand::BlurReload {
                self.queued_redraw_requested = true;
            }
            return Some(match serde_json::to_value(snapshot) {
                Ok(result) => ControlResponse::success(request.id, result),
                Err(_) => ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::Internal, "blur policy snapshot failed"),
                ),
            });
        }
        let result = match command {
            ControlCommand::Version => serde_json::to_value(VersionSnapshot {
                protocol_version: oblivion_one::control::CONTROL_VERSION,
                compositor_name: "Typhon".to_string(),
                compositor_version: env!("CARGO_PKG_VERSION").to_string(),
                git_commit: option_env!("GIT_COMMIT").map(str::to_string),
                build_profile: if cfg!(debug_assertions) {
                    "debug".to_string()
                } else {
                    "release".to_string()
                },
                rustc_version: option_env!("RUSTC_VERSION").map(str::to_string),
            }),
            ControlCommand::Status => {
                let (_, mapped, minimized) = self.server.control_window_counts();
                serde_json::to_value(StatusSnapshot {
                    instance: self.server.socket_name().to_string(),
                    wayland_display: self.server.socket_name().to_string(),
                    uptime_ms: self
                        .started_at
                        .elapsed()
                        .as_millis()
                        .min(u128::from(u64::MAX)) as u64,
                    session_state: self.session.control_state(),
                    shutdown_state: self.shutdown.state().as_str().to_string(),
                    output_count: if self.head.scanout_destroyed { 0 } else { 1 },
                    mapped_window_count: mapped,
                    minimized_window_count: minimized,
                    active_window: self
                        .server
                        .control_active_window_snapshot()
                        .map(|window| window.id),
                    xwayland: XwaylandStatusSnapshot {
                        configured: !matches!(
                            self.xwayland.state_kind(),
                            oblivion_one::xwayland::XwaylandStateKind::Disabled
                        ),
                        state: self.xwayland.state_kind().as_str().to_string(),
                        generation: self
                            .xwayland
                            .generation()
                            .map(|generation| generation.get()),
                    },
                    control: ControlStatusSnapshot {
                        endpoint_active: !self.shutdown.is_complete(),
                        client_count: u32::try_from(self.control_server.client_count())
                            .unwrap_or(u32::MAX),
                        accepted: self.control_server.counters().accepted,
                    },
                    controllers: self.controller_observer_snapshot(),
                })
            }
            ControlCommand::Performance => serde_json::to_value(self.performance_snapshot()),
            ControlCommand::Doctor => {
                let output_available = !self.head.scanout_destroyed;
                let session_severity = self.session.doctor_severity();
                let direct_state = self.direct_scanout_state();
                // Scene analysis is intentionally a doctor-only snapshot, not frame-loop state.
                let direct_scene_analysis = self.server.direct_scanout_scene_analysis();
                let semantic_solitary_fullscreen = direct_scene_analysis
                    .candidate
                    .as_ref()
                    .is_some_and(|candidate| {
                        self.server
                            .direct_scanout_solitary_fullscreen(candidate.root_surface_id)
                    });
                let visible_above = self.server.direct_scanout_layer_shell_doctor_details(
                    &direct_scene_analysis.coverage.visible_content_above,
                );
                let effects = self
                    .server
                    .direct_scanout_effect_doctor_details(&direct_scene_analysis);
                let scanout_capabilities = self.head.scanout.dmabuf_scanout_capabilities();
                let direct_scene = DirectScanoutDoctorScene::from_analysis(
                    &direct_scene_analysis,
                    semantic_solitary_fullscreen,
                    scanout_capabilities.as_ref(),
                    visible_above,
                    &effects,
                );
                let direct_runtime = DirectScanoutDoctorRuntime {
                    direct_pending: self.head.scanout.direct_scanout_pending(),
                    direct_inhibited: self.head.scanout.direct_scanout_inhibited(),
                    worker_transport: self.head.kms_commit_worker_transport.as_str(),
                    worker_running: self
                        .head
                        .kms_commit_worker
                        .as_ref()
                        .is_some_and(|worker| worker.fatal_reason().is_none()),
                    atomic_commit_pending: self.head.atomic_commit_arbiter.atomic_commit_pending(),
                    ready_frame_queued: self.head.scanout.ready_frame_queued(),
                    output_render_in_progress: self.head.scanout.output_render_in_progress(),
                    pending_interactive_visual_work: self
                        .server
                        .has_pending_interactive_visual_work(),
                    session_active: self.session.permits_output(),
                };
                let direct_counters = self.head.scanout.direct_scanout_counters();
                let direct_detail = format_direct_scanout_doctor_detail(
                    &direct_scene,
                    direct_state,
                    direct_runtime,
                    direct_counters.as_ref(),
                );
                let source_surface_id = direct_scene.scanout_source;
                let source_fourcc = direct_scene
                    .scanout_format
                    .as_ref()
                    .map(|format| format.fourcc);
                let feedback_doctor = self
                    .server
                    .dmabuf_feedback_doctor_state(source_surface_id, source_fourcc);
                let direct_detail = format!(
                    "{direct_detail} dmabuf_kms_preferred_requested={} dmabuf_kms_preferred_effective={} dmabuf_renderer_pairs_raw={} dmabuf_kms_presentable_pairs={} dmabuf_renderer_pairs_advertised={} dmabuf_renderer_pairs_removed={} surface_feedback_hint_active={} surface_feedback_hint_surface={} surface_feedback_updates={} surface_feedback_duplicate_suppressed={} surface_feedback_live_resources={} surface_feedback_snapshot_variants={} surface_feedback_snapshots_consistent={} scanout_capability_pair_count={} scanout_capability_source_format={} surface_feedback_scanout_pair_count={} surface_feedback_source_format={} surface_feedback_fallback_pair_count={} surface_feedback_fallback_source_format={}",
                    feedback_doctor.dmabuf_kms_preferred_requested,
                    feedback_doctor.dmabuf_kms_preferred_effective,
                    feedback_doctor.dmabuf_renderer_pairs_raw,
                    feedback_doctor.dmabuf_kms_presentable_pairs,
                    feedback_doctor.dmabuf_renderer_pairs_advertised,
                    feedback_doctor.dmabuf_renderer_pairs_removed,
                    feedback_doctor.hint_active,
                    feedback_doctor
                        .hint_surface
                        .map_or_else(|| "none".to_string(), |surface| surface.to_string()),
                    feedback_doctor.updates,
                    feedback_doctor.duplicate_suppressed,
                    feedback_doctor.live_resources,
                    feedback_doctor.snapshot_variants,
                    feedback_doctor.snapshots_consistent,
                    feedback_doctor.scanout_capability_pair_count,
                    format_dmabuf_feedback_source_format(
                        source_fourcc,
                        Some(&feedback_doctor.scanout_capability_source_modifiers),
                    ),
                    feedback_doctor
                        .advertised_scanout_pair_count
                        .map_or_else(|| "none".to_string(), |count| count.to_string()),
                    format_dmabuf_feedback_source_format(
                        source_fourcc,
                        feedback_doctor.advertised_source_modifiers.as_deref(),
                    ),
                    feedback_doctor
                        .advertised_fallback_pair_count
                        .map_or_else(|| "none".to_string(), |count| count.to_string()),
                    format_dmabuf_feedback_source_format(
                        source_fourcc,
                        feedback_doctor
                            .advertised_fallback_source_modifiers
                            .as_deref(),
                    ),
                );
                let dmem_snapshot = self.dmem_foreground.snapshot();
                let app_scope_snapshot = oblivion_one::application_scope::snapshot();
                let mut checks = vec![
                    doctor_check(
                        "control.endpoint",
                        DoctorSeverity::Ok,
                        "secure endpoint active",
                    ),
                    doctor_check(
                        "session.state",
                        session_severity,
                        format!("session {}", self.session.state_name()),
                    ),
                    doctor_check(
                        "output.available",
                        if output_available {
                            DoctorSeverity::Ok
                        } else {
                            DoctorSeverity::Error
                        },
                        if output_available {
                            "active output available"
                        } else {
                            "no active output"
                        },
                    ),
                    doctor_check(
                        "kms.backend",
                        DoctorSeverity::Ok,
                        self.head.kms_backend.effective_kind().as_str(),
                    ),
                    doctor_check(
                        "renderer.backend",
                        DoctorSeverity::Ok,
                        self.head.scanout.kind().as_str(),
                    ),
                    doctor_check(
                        "output.mode",
                        if output_available {
                            DoctorSeverity::Ok
                        } else {
                            DoctorSeverity::Error
                        },
                        self.head.mode_label.clone(),
                    ),
                    doctor_check_with_detail(
                        "cursor.backend",
                        DoctorSeverity::Ok,
                        self.head.cursor_render_mode.as_str(),
                        self.cursor_presentation_diagnostic(),
                    ),
                    doctor_check(
                        "cursor.configuration",
                        self.cursor_configuration_doctor_severity(),
                        format!(
                            "desired={}@{} active={}@{} source={} persistence={} asset={}",
                            self.cursor_manager.desired_configuration().theme,
                            self.cursor_manager.desired_configuration().size_px,
                            self.cursor_manager.active_configuration().theme,
                            self.cursor_manager.active_configuration().size_px,
                            self.cursor_manager.source().as_str(),
                            self.cursor_manager.persistence().as_str(),
                            self.cursor_manager.asset_source().as_str(),
                        ),
                    ),
                    doctor_check(
                        "xwayland.state",
                        match self.xwayland.state_kind() {
                            oblivion_one::xwayland::XwaylandStateKind::Failed => {
                                DoctorSeverity::Warning
                            }
                            oblivion_one::xwayland::XwaylandStateKind::Disabled => {
                                DoctorSeverity::Ok
                            }
                            _ => DoctorSeverity::Ok,
                        },
                        format!("XWayland {}", self.xwayland.state_kind().as_str()),
                    ),
                    doctor_check_with_detail(
                        "dmem_foreground.state",
                        dmem_snapshot.doctor_severity(),
                        format!("dmem foreground policy={}", dmem_snapshot.policy.as_str()),
                        dmem_snapshot.detail(),
                    ),
                    doctor_check_with_detail(
                        "app_scopes.state",
                        app_scope_snapshot.doctor_severity(),
                        format!(
                            "application scopes policy={}",
                            app_scope_snapshot.policy.as_str()
                        ),
                        app_scope_snapshot.detail(),
                    ),
                    doctor_check(
                        "shutdown.state",
                        if self.shutdown.is_complete() {
                            DoctorSeverity::Warning
                        } else {
                            DoctorSeverity::Ok
                        },
                        self.shutdown.state().as_str(),
                    ),
                    doctor_check(
                        "kms_worker.state",
                        kms_worker_doctor_severity(
                            self.head.kms_commit_worker_policy,
                            self.head.kms_commit_worker_transport,
                            self.head.kms_commit_worker_startup,
                            self.head.kms_commit_worker.is_some(),
                        ),
                        format!(
                            "policy={} transport={} startup={}",
                            self.head.kms_commit_worker_policy.as_str(),
                            self.head.kms_commit_worker_transport.as_str(),
                            self.head.kms_commit_worker_startup.as_str()
                        ),
                    ),
                    doctor_check_with_detail(
                        "direct_scanout.state",
                        direct_scanout_doctor_severity(
                            self.direct_scanout_preference.enabled(),
                            direct_state,
                        ),
                        format!(
                            "policy={} runtime_state={}",
                            self.direct_scanout_preference.as_str(),
                            direct_state.as_str()
                        ),
                        direct_detail,
                    ),
                    doctor_check(
                        "triple_buffering.state",
                        oblivion_one::native::adaptive_buffering::triple_buffering_doctor_severity(
                            self.head.triple_buffer_policy,
                            self.head.adaptive_buffering.mode(),
                            self.head
                                .adaptive_buffering
                                .force_unavailable_blocker()
                                .is_some(),
                        ),
                        format!(
                            "policy={} mode={}",
                            self.head.triple_buffer_policy.as_str(),
                            self.head.adaptive_buffering.mode().as_str()
                        ),
                    ),
                    doctor_check_with_detail(
                        "vrr.fullscreen_antiflicker",
                        DoctorSeverity::Ok,
                        "fullscreen VRR cadence guard",
                        self.head.vrr_cadence.fullscreen_guard_diagnostic(),
                    ),
                    doctor_check_with_detail(
                        "presentation.mode",
                        DoctorSeverity::Ok,
                        "presentation mode decision",
                        match &*self.head.scanout {
                            crate::native_output::scanout::NativeScanoutBackend::AtomicEglGbm(
                                explicit,
                            ) => explicit.presentation_decision_detail(),
                            _ => "unavailable: not the explicit Atomic EGL/GBM path".to_string(),
                        },
                    ),
                    doctor_check(
                        "vrr.state",
                        vrr_doctor_severity(
                            self.effective_head_vrr_policy(),
                            self.head.kms_backend.atomic_vrr_capable(),
                        ),
                        format!(
                            "policy={} atomic_capable={}",
                            self.effective_head_vrr_policy().as_str(),
                            self.head.kms_backend.atomic_vrr_capable()
                        ),
                    ),
                ];
                checks.extend(
                    oblivion_one::native::scheduling_qos::diagnostic_snapshots()
                        .into_iter()
                        .map(|snapshot| {
                            let severity = if snapshot.degradation_reason.is_some() {
                                DoctorSeverity::Warning
                            } else {
                                DoctorSeverity::Ok
                            };
                            doctor_check_with_detail(
                                &format!("scheduling_qos.{}", snapshot.role.as_str()),
                                severity,
                                format!(
                                    "role={} tid={} effective={}",
                                    snapshot.role.as_str(),
                                    snapshot.tid,
                                    snapshot.effective_class.as_str()
                                ),
                                snapshot.detail(),
                            )
                        }),
                );
                serde_json::to_value(DoctorSnapshot {
                    healthy: checks
                        .iter()
                        .all(|check| matches!(check.severity, DoctorSeverity::Ok)),
                    checks,
                })
            }
            ControlCommand::Outputs => serde_json::to_value(self.control_output_list_snapshot()),
            ControlCommand::Windows => self
                .server
                .control_window_list_snapshot()
                .and_then(serde_json::to_value),
            ControlCommand::ActiveWindow => serde_json::to_value(ActiveWindowSnapshot {
                window: self.server.control_active_window_snapshot(),
            }),
            ControlCommand::CursorGet => {
                if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                    self.cursor_manager.note_validation_failure();
                    return Some(cursor_argument_failure(request.id));
                }
                self.cursor_manager.note_get();
                serde_json::to_value(self.cursor_snapshot())
            }
            ControlCommand::CursorSetTheme => {
                let args = match serde_json::from_value::<CursorThemeArgs>(request.args) {
                    Ok(args) => args,
                    Err(_) => {
                        self.cursor_manager.note_validation_failure();
                        return Some(cursor_argument_failure(request.id));
                    }
                };
                let configuration = match self.cursor_manager.configuration_for_theme(&args.theme) {
                    Ok(configuration) => configuration,
                    Err(error) => return Some(cursor_failure(request.id, error)),
                };
                return self.queue_cursor_operation(
                    token,
                    request.id,
                    CursorIoOperation::Apply {
                        job_id: CursorJobId(0),
                        configuration,
                        persist: true,
                        kind: CursorMutationKind::Theme,
                    },
                );
            }
            ControlCommand::CursorSetSize => {
                let args = match serde_json::from_value::<CursorSizeArgs>(request.args) {
                    Ok(args) => args,
                    Err(_) => {
                        self.cursor_manager.note_validation_failure();
                        return Some(cursor_argument_failure(request.id));
                    }
                };
                let configuration = match self.cursor_manager.configuration_for_size(args.size_px) {
                    Ok(configuration) => configuration,
                    Err(error) => return Some(cursor_failure(request.id, error)),
                };
                return self.queue_cursor_operation(
                    token,
                    request.id,
                    CursorIoOperation::Apply {
                        job_id: CursorJobId(0),
                        configuration,
                        persist: true,
                        kind: CursorMutationKind::Size,
                    },
                );
            }
            ControlCommand::CursorSet => {
                let args = match serde_json::from_value::<CursorSetArgs>(request.args) {
                    Ok(args) => args,
                    Err(_) => {
                        self.cursor_manager.note_validation_failure();
                        return Some(cursor_argument_failure(request.id));
                    }
                };
                let configuration = match self
                    .cursor_manager
                    .configuration_for_values(&args.theme, args.size_px)
                {
                    Ok(configuration) => configuration,
                    Err(error) => return Some(cursor_failure(request.id, error)),
                };
                return self.queue_cursor_operation(
                    token,
                    request.id,
                    CursorIoOperation::Apply {
                        job_id: CursorJobId(0),
                        configuration,
                        persist: true,
                        kind: CursorMutationKind::Combined,
                    },
                );
            }
            ControlCommand::CursorReload => {
                if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                    self.cursor_manager.note_validation_failure();
                    return Some(cursor_argument_failure(request.id));
                }
                return self.queue_cursor_operation(
                    token,
                    request.id,
                    CursorIoOperation::Reload {
                        job_id: CursorJobId(0),
                    },
                );
            }
            ControlCommand::DecorationStatus => {
                let (selected_theme, active_theme, schema_version, generation, source, last_error) =
                    self.server.decoration_theme_status();
                serde_json::to_value(DecorationThemeSnapshot {
                    selected_theme,
                    active_theme,
                    schema_version,
                    generation,
                    source,
                    last_error,
                })
            }
            ControlCommand::DecorationList => {
                let (selected_theme, ..) = self.server.decoration_theme_status();
                serde_json::to_value(DecorationThemeListSnapshot {
                    themes: self.server.decoration_theme_list(),
                    selected_theme,
                })
            }
            ControlCommand::DecorationSetTheme => {
                let args = match serde_json::from_value::<DecorationThemeArgs>(request.args) {
                    Ok(args) => args,
                    Err(_) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::InvalidArgument,
                                "decoration set-theme requires a theme",
                            ),
                        ));
                    }
                };
                if let Err(error) = self.server.set_decoration_theme(&args.theme) {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::InvalidArgument, error),
                    ));
                }
                let (selected_theme, active_theme, schema_version, generation, source, last_error) =
                    self.server.decoration_theme_status();
                serde_json::to_value(DecorationThemeSnapshot {
                    selected_theme,
                    active_theme,
                    schema_version,
                    generation,
                    source,
                    last_error,
                })
            }
            ControlCommand::DecorationReload => {
                if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "decoration reload takes no arguments",
                        ),
                    ));
                }
                if let Err(error) = self.server.reload_decoration_theme() {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, error),
                    ));
                }
                let (selected_theme, active_theme, schema_version, generation, source, last_error) =
                    self.server.decoration_theme_status();
                serde_json::to_value(DecorationThemeSnapshot {
                    selected_theme,
                    active_theme,
                    schema_version,
                    generation,
                    source,
                    last_error,
                })
            }
            _ => {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidCommand,
                        "command is not available in M3",
                    ),
                ));
            }
        };
        match result {
            Ok(result) => Some(ControlResponse::success(request.id, result)),
            Err(_) => Some(ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "control snapshot failed"),
            )),
        }
    }
}

impl NativeRuntime {
    /// `pointer.config.get` takes no arguments; `pointer.config.set` takes a
    /// whole configuration, saves it, then applies it to every mouse.
    fn dispatch_pointer_configuration(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        use oblivion_one::pointer_control::PointerConfiguration;
        let configuration = if command == ControlCommand::PointerConfigurationGet {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "pointer.config.get takes no arguments",
                    ),
                );
            }
            self.pointer_control.configuration()
        } else {
            let requested = match serde_json::from_value::<PointerConfiguration>(request.args)
                .map_err(|error| error.to_string())
                .and_then(|value| value.validate().map_err(str::to_owned))
            {
                Ok(value) => value,
                Err(detail) => {
                    return ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid pointer configuration",
                        )
                        .with_detail(detail),
                    );
                }
            };
            match self.pointer_control.set_configuration(requested) {
                Ok(saved) => {
                    self.input_devices.set_pointer_configuration(saved);
                    saved
                }
                Err(error) => {
                    return ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, error.to_string()),
                    );
                }
            }
        };
        match serde_json::to_value(configuration) {
            Ok(result) => ControlResponse::success(request.id, result),
            Err(_) => ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "pointer snapshot failed"),
            ),
        }
    }

    /// `shortcuts.get` and `shortcuts.reset` take no arguments;
    /// `shortcuts.set` saves one shortcut's keys, then applies them;
    /// `shortcuts.record` lets the next combination reach the focused window.
    /// All but the last answer with every shortcut.
    fn dispatch_shortcuts(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        use oblivion_one::shortcut_control::{
            CustomChange, CustomRemoval, ShortcutChange, ShortcutError,
        };
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Record {
            active: bool,
        }
        let id = request.id;
        let invalid = || {
            ControlResponse::failure(
                id,
                ControlError::new(ControlErrorCode::InvalidArgument, "invalid arguments"),
            )
        };
        let next = match command {
            ControlCommand::ShortcutsRecord => {
                let Ok(record) = serde_json::from_value::<Record>(request.args) else {
                    return invalid();
                };
                self.input_state.record_shortcut(record.active);
                return ControlResponse::success(
                    id,
                    serde_json::json!({ "recording": record.active }),
                );
            }
            ControlCommand::ShortcutsSet => {
                let Ok(change) = serde_json::from_value::<ShortcutChange>(request.args) else {
                    return invalid();
                };
                Some(self.shortcut_control.configuration().with(
                    &change.id,
                    change.chords,
                    change.replace,
                ))
            }
            ControlCommand::ShortcutsCustomSet => {
                let Ok(change) = serde_json::from_value::<CustomChange>(request.args) else {
                    return invalid();
                };
                Some(self.shortcut_control.configuration().with_custom(
                    change.id.as_deref(),
                    &change.name,
                    &change.command,
                ))
            }
            ControlCommand::ShortcutsCustomRemove => {
                let Ok(removal) = serde_json::from_value::<CustomRemoval>(request.args) else {
                    return invalid();
                };
                let configuration = self.shortcut_control.configuration();
                Some(configuration.without_custom(&removal.id))
            }
            _ => {
                if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                    return invalid();
                }
                (command == ControlCommand::ShortcutsReset)
                    .then(|| Ok(self.shortcut_control.configuration().restored()))
            }
        };
        if let Some(next) = next {
            match next.and_then(|next| self.shortcut_control.save(next)) {
                Ok(()) => self
                    .input_state
                    .set_shortcuts(self.shortcut_control.configuration()),
                Err(error) => {
                    let code = if error == ShortcutError::Unsaved {
                        ControlErrorCode::Internal
                    } else {
                        ControlErrorCode::InvalidArgument
                    };
                    return ControlResponse::failure(
                        id,
                        ControlError::new(code, "the shortcut was not changed")
                            .with_detail(error.detail()),
                    );
                }
            }
        }
        match serde_json::to_value(self.shortcut_control.configuration().snapshot()) {
            Ok(result) => ControlResponse::success(id, result),
            Err(_) => ControlResponse::failure(
                id,
                ControlError::new(ControlErrorCode::Internal, "shortcut snapshot failed"),
            ),
        }
    }
}
