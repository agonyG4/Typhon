use super::*;

#[derive(Debug, Clone, Copy)]
struct PointerButtonPressState {
    button: u32,
    delivery: Option<NativePointerButtonDelivery>,
    interaction_modifiers: Option<ModifierMask>,
}

/// How long Settings may wait for a new shortcut.
const SHORTCUT_RECORDING_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The native view of the input state saved while a secondary head presents.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NativeInputHeadView {
    cursor_x: f64,
    cursor_y: f64,
    output_width: u32,
    output_height: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct NativeInputState {
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    pub(crate) cursor_x: f64,
    pub(crate) cursor_y: f64,
    /// Logical rectangles `(x, y, width, height)` of the other outputs the
    /// pointer may enter; the native output is always `(0, 0)` sized
    /// `output_width` x `output_height`.
    secondary_pointer_regions: Vec<(i32, i32, u32, u32)>,
    pub(crate) hot_corners: HotCorners,
    pub(crate) keyboard_shortcuts_inhibited: bool,
    greeter_mode: bool,
    keyboard_shortcut_inhibition_generation: u64,
    pub(crate) pointer_constraint: NativePointerConstraintState,
    debug_input_epoch: Option<u64>,
    debug_constraint_id: Option<PointerConstraintBackendId>,
    pub(crate) binding_manager: AstreaBindingManager,
    /// Until when Settings may read a new shortcut.
    shortcut_recording_until: Option<std::time::Instant>,
    pub(crate) cursor_visible: bool,
    pub(crate) forwarded_control_keys: Vec<u16>,
    pub(crate) forwarded_client_keys: Vec<u16>,
    pub(crate) pressed_deferred_modifier_keys: Vec<u16>,
    pub(crate) forwarded_deferred_modifier_keys: Vec<u16>,
    pub(crate) suppressed_vt_switch_keys: Vec<u16>,
    keyboard_sources: KeyboardSourceLedger,
    keyboard_symbolic_presses: KeyboardSymbolicPressLedger,
    keyboard_repeat: KeyboardRepeatState,
    #[cfg(test)]
    pub(crate) source_removal_modifier_release_routes: Vec<(u16, ModifierMask)>,
    pressed_pointer_buttons: Vec<PointerButtonPressState>,
}

impl NativeInputState {
    #[cfg(test)]
    pub(crate) fn new(output_width: u32, output_height: u32) -> Self {
        Self::new_with_repeat_config(output_width, output_height, KeyboardRepeatConfig::default())
    }

    pub(crate) fn new_with_repeat_config(
        output_width: u32,
        output_height: u32,
        repeat_config: KeyboardRepeatConfig,
    ) -> Self {
        Self {
            output_width: output_width.max(1),
            output_height: output_height.max(1),
            cursor_x: f64::from(output_width.max(1)) / 2.0,
            cursor_y: f64::from(output_height.max(1)) / 2.0,
            secondary_pointer_regions: Vec::new(),
            hot_corners: HotCorners::default(),
            keyboard_shortcuts_inhibited: false,
            greeter_mode: false,
            keyboard_shortcut_inhibition_generation: 0,
            pointer_constraint: NativePointerConstraintState::None,
            debug_input_epoch: None,
            debug_constraint_id: None,
            binding_manager: AstreaBindingManager::default(),
            shortcut_recording_until: None,
            cursor_visible: true,
            forwarded_control_keys: Vec::new(),
            forwarded_client_keys: Vec::new(),
            pressed_deferred_modifier_keys: Vec::new(),
            forwarded_deferred_modifier_keys: Vec::new(),
            suppressed_vt_switch_keys: Vec::new(),
            keyboard_sources: KeyboardSourceLedger::default(),
            keyboard_symbolic_presses: KeyboardSymbolicPressLedger::default(),
            keyboard_repeat: KeyboardRepeatState::configured(repeat_config),
            #[cfg(test)]
            source_removal_modifier_release_routes: Vec::new(),
            pressed_pointer_buttons: Vec::new(),
        }
    }

    pub(crate) fn enable_greeter_mode(&mut self) {
        self.greeter_mode=true;
        self.binding_manager=AstreaBindingManager::from_specs(Vec::new()).expect("empty bindings");
        self.hot_corners=HotCorners::default();
    }

    /// Whether the cursor lies on the output whose view the input state
    /// currently has: the native output, or a secondary head while it
    /// presents through [`Self::enter_head_view`].
    pub(crate) fn cursor_on_output(&self) -> bool {
        (0.0..f64::from(self.output_width)).contains(&self.cursor_x)
            && (0.0..f64::from(self.output_height)).contains(&self.cursor_y)
    }

    /// Shows the cursor in a secondary head's local space for that head's
    /// presentation: positions shift by the head origin and bounds become
    /// the head size. [`Self::leave_head_view`] restores the native view.
    pub(crate) fn enter_head_view(
        &mut self,
        (x, y, width, height): (i32, i32, u32, u32),
    ) -> NativeInputHeadView {
        let saved = NativeInputHeadView {
            cursor_x: self.cursor_x,
            cursor_y: self.cursor_y,
            output_width: self.output_width,
            output_height: self.output_height,
        };
        self.cursor_x -= f64::from(x);
        self.cursor_y -= f64::from(y);
        self.output_width = width.max(1);
        self.output_height = height.max(1);
        saved
    }

    pub(crate) fn leave_head_view(&mut self, saved: NativeInputHeadView) {
        self.cursor_x = saved.cursor_x;
        self.cursor_y = saved.cursor_y;
        self.output_width = saved.output_width;
        self.output_height = saved.output_height;
    }

    /// Replaces the other outputs the pointer may cross into and pulls the
    /// cursor back inside the layout when its output went away.
    pub(crate) fn set_secondary_pointer_regions(
        &mut self,
        regions: Vec<(i32, i32, u32, u32)>,
    ) -> NativeInputEffect {
        self.secondary_pointer_regions = regions
            .into_iter()
            .filter(|(_, _, width, height)| *width > 0 && *height > 0)
            .collect();
        let position = self.clamp_to_pointer_layout(self.cursor_x, self.cursor_y);
        let mut effect = NativeInputEffect::default();
        if (position.x, position.y) != (self.cursor_x, self.cursor_y) {
            self.cursor_x = position.x;
            self.cursor_y = position.y;
            effect.mark_cursor_moved(self.cursor_x, self.cursor_y);
        }
        effect
    }

    /// The point of the output layout nearest `(x, y)`: unchanged inside any
    /// output, otherwise clamped into the closest one.
    pub(crate) fn clamp_to_pointer_layout(&self, x: f64, y: f64) -> CompositorOutputPosition {
        let native = (0, 0, self.output_width, self.output_height);
        let mut best: Option<(f64, CompositorOutputPosition)> = None;
        for (left, top, width, height) in
            std::iter::once(native).chain(self.secondary_pointer_regions.iter().copied())
        {
            let left = f64::from(left);
            let top = f64::from(top);
            let clamped = CompositorOutputPosition {
                x: x.clamp(left, left + f64::from(width.max(1) - 1)),
                y: y.clamp(top, top + f64::from(height.max(1) - 1)),
            };
            let distance = (clamped.x - x).powi(2) + (clamped.y - y).powi(2);
            if distance == 0.0 {
                return clamped;
            }
            if best.is_none_or(|(best_distance, _)| distance < best_distance) {
                best = Some((distance, clamped));
            }
        }
        best.map_or(CompositorOutputPosition { x, y }, |(_, position)| position)
    }

    pub(crate) fn reconfigure_output_bounds(
        &mut self,
        output_width: u32,
        output_height: u32,
    ) -> NativeInputEffect {
        self.output_width = output_width.max(1);
        self.output_height = output_height.max(1);
        let locked_anchor = match &self.pointer_constraint {
            NativePointerConstraintState::Locked { anchor } => {
                Some(self.clamp_to_pointer_layout(anchor.x, anchor.y))
            }
            _ => None,
        };
        match &mut self.pointer_constraint {
            NativePointerConstraintState::None => {}
            NativePointerConstraintState::Locked { anchor } => {
                if let Some(clamped) = locked_anchor {
                    anchor.x = clamped.x;
                    anchor.y = clamped.y;
                }
            }
            NativePointerConstraintState::Confined { region } => {
                *region = region.clipped_to_output(self.output_width, self.output_height);
            }
        }
        let position = self
            .pointer_constraint
            .constrain_position(self.clamp_to_pointer_layout(self.cursor_x, self.cursor_y));
        self.cursor_x = position.x;
        self.cursor_y = position.y;
        let mut effect = NativeInputEffect::default();
        effect.mark_cursor_moved(self.cursor_x, self.cursor_y);
        effect
    }

    pub(crate) fn reconcile_keyboard_shortcut_inhibition(
        &mut self,
        snapshot: KeyboardShortcutInhibitionSnapshot,
    ) -> NativeInputEffect {
        if snapshot.generation == self.keyboard_shortcut_inhibition_generation {
            return NativeInputEffect::default();
        }

        let generation_before = self.keyboard_shortcut_inhibition_generation;
        let inhibited_before = self.keyboard_shortcuts_inhibited;
        self.keyboard_shortcut_inhibition_generation = snapshot.generation;
        if snapshot.session_locked != self.binding_manager.session_locked() {
            self.binding_manager
                .set_session_locked(snapshot.session_locked);
            if snapshot.session_locked {
                self.keyboard_repeat.cancel();
                self.hot_corners.cancel();
            }
        }
        if self.keyboard_shortcuts_inhibited == snapshot.effective {
            input_trace_log(|| {
                format!(
                    "event=shortcut_inhibition generation={} generation_before={} before={} after={}",
                    snapshot.generation, generation_before, inhibited_before, snapshot.effective,
                )
            });
            return NativeInputEffect::default();
        }

        let was_inhibited = self.keyboard_shortcuts_inhibited;
        self.keyboard_shortcuts_inhibited = snapshot.effective;
        input_trace_log(|| {
            format!(
                "event=shortcut_inhibition generation={} generation_before={} before={} after={}",
                snapshot.generation, generation_before, inhibited_before, snapshot.effective,
            )
        });
        self.cancel_keyboard_repeat_if_shortcut_inhibited(snapshot);
        let mut effect = NativeInputEffect::default();
        if !was_inhibited && snapshot.effective {
            self.binding_manager
                .cancel_shortcut_sequences_for_inhibition();
            self.replay_deferred_modifiers(&mut effect);
        }
        effect
    }

    pub(crate) fn cancel_keyboard_repeat_if_shortcut_inhibited(
        &mut self,
        snapshot: KeyboardShortcutInhibitionSnapshot,
    ) {
        self.keyboard_repeat
            .cancel_if_respected_inhibition(snapshot.effective);
    }

    pub(crate) fn cursor_position(&self) -> (i32, i32) {
        (self.cursor_x.round() as i32, self.cursor_y.round() as i32)
    }

    pub(crate) fn cursor_position_f64(&self) -> CompositorOutputPosition {
        CompositorOutputPosition {
            x: self.cursor_x,
            y: self.cursor_y,
        }
    }

    pub(crate) fn set_native_input_epoch_debug(
        &mut self,
        epoch: Option<u64>,
        constraint_id: Option<PointerConstraintBackendId>,
    ) {
        self.debug_input_epoch = epoch;
        self.debug_constraint_id = constraint_id;
    }

    pub(crate) fn trace_semantic_input_event(
        &self,
        epoch: u64,
        event_index: usize,
        event: &NativeHardwareInputEvent,
    ) {
        if !input_trace_enabled() {
            return;
        }
        match event {
            NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::Key {
                device,
                code,
                pressed,
            }) => {
                let modifiers_before = self.active_modifier_mask();
                input_trace_log(|| {
                    format!(
                        "event=semantic_input epoch={epoch} index={event_index} kind=keyboard_key device={} code={} key_name={} pressed={} modifiers_before={modifiers_before:?}",
                        device.get(),
                        code,
                        linux_key_name(*code),
                        pressed,
                    )
                });
            }
            NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::SourceRemoved {
                device,
            }) => {
                let modifiers_before = self.active_modifier_mask();
                input_trace_log(|| {
                    format!(
                        "event=semantic_input epoch={epoch} index={event_index} kind=keyboard_source_removed device={} modifiers_before={modifiers_before:?}",
                        device.get(),
                    )
                });
            }
            NativeHardwareInputEvent::PointerButton { button, pressed } => {
                let modifiers_before = self.active_modifier_mask();
                input_trace_log(|| {
                    format!(
                        "event=semantic_input epoch={epoch} index={event_index} kind=pointer_button button={button} button_name={} pressed={} modifiers_before={modifiers_before:?}",
                        linux_pointer_button_name(*button),
                        pressed,
                    )
                });
            }
            NativeHardwareInputEvent::PointerMotion(_)
            | NativeHardwareInputEvent::PointerAxis(_)
            | NativeHardwareInputEvent::PointerGesture(_) => {}
        }
    }

    pub(crate) fn set_pointer_locked_at(&mut self, anchor: CompositorOutputPosition) {
        self.pointer_constraint = NativePointerConstraintState::Locked { anchor };
    }

    pub(crate) fn set_pointer_confined(&mut self, region: OutputRegion) {
        self.pointer_constraint = NativePointerConstraintState::Confined { region };
        let position = self
            .pointer_constraint
            .constrain_position(CompositorOutputPosition {
                x: self.cursor_x,
                y: self.cursor_y,
            });
        self.cursor_x = position.x;
        self.cursor_y = position.y;
    }

    pub(crate) fn clear_pointer_constraint(&mut self) {
        self.pointer_constraint = NativePointerConstraintState::None;
    }

    pub(crate) fn set_cursor_visible(&mut self, visible: bool) -> bool {
        if self.cursor_visible == visible {
            return false;
        }
        self.cursor_visible = visible;
        true
    }

    /// Raw backend/theme-fallback visibility. Presentation must resolve the
    /// effective cursor source before treating this as final visibility.
    pub(crate) const fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// The backend/theme visibility signal, named for its non-authoritative role.
    pub(crate) const fn theme_fallback_visible(&self) -> bool {
        self.cursor_visible
    }

    pub(crate) fn restore_cursor_position(
        &mut self,
        position: CompositorOutputPosition,
    ) -> NativeInputEffect {
        let position = self.clamp_to_pointer_layout(position.x, position.y);
        self.cursor_x = position.x;
        self.cursor_y = position.y;
        let mut effect = NativeInputEffect::default();
        effect.mark_cursor_moved(self.cursor_x, self.cursor_y);
        effect
    }

    pub(crate) fn desktop_visual_state(
        &self,
        cursor_mode: NativeCursorRenderMode,
        cursor_visible: bool,
    ) -> DesktopVisualState {
        match cursor_mode {
            NativeCursorRenderMode::Software if cursor_visible => {
                let (x, y) = self.cursor_position();
                DesktopVisualState::with_cursor(x, y)
            }
            NativeCursorRenderMode::Software
            | NativeCursorRenderMode::SoftwareClient
            | NativeCursorRenderMode::Hardware => DesktopVisualState::wallpaper_only(),
        }
    }

    #[cfg(test)]
    pub(crate) fn handle_hardware_input_event_at(
        &mut self,
        event: NativeHardwareInputEvent,
        now_ns: u64,
    ) -> NativeInputEffect {
        self.handle_hardware_input_event_at_with_symbolic(event, None, now_ns)
    }

    pub(crate) fn handle_hardware_input_event_at_with_symbolic(
        &mut self,
        event: NativeHardwareInputEvent,
        symbolic: Option<KeyboardSymbolicSnapshot>,
        now_ns: u64,
    ) -> NativeInputEffect {
        match event {
            NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::Key {
                device,
                code,
                pressed,
            }) => self.handle_keyboard_key_event(device, code, pressed, symbolic, now_ns),
            NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::SourceRemoved {
                device,
            }) => self.handle_keyboard_source_removed(device, now_ns),
            NativeHardwareInputEvent::PointerButton { button, pressed } => {
                self.handle_pointer_button(button, pressed)
            }
            NativeHardwareInputEvent::PointerMotion(sample) => self.handle_pointer_motion(sample),
            NativeHardwareInputEvent::PointerAxis(frame) => self.handle_pointer_axis_frame(frame),
            NativeHardwareInputEvent::PointerGesture(event) => NativeInputEffect {
                pointer_gestures: vec![event],
                ..Default::default()
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn handle_hardware_input_event(
        &mut self,
        event: NativeHardwareInputEvent,
    ) -> NativeInputEffect {
        self.handle_hardware_input_event_at(event, 0)
    }

    fn handle_keyboard_key_event(
        &mut self,
        device: KeyboardDeviceId,
        code: u16,
        pressed: bool,
        symbolic: Option<KeyboardSymbolicSnapshot>,
        now_ns: u64,
    ) -> NativeInputEffect {
        let modifiers_before = self.active_modifier_mask();
        let trace_enabled = input_trace_enabled();
        let (aggregate_owners_before, left_meta_owners_before, right_meta_owners_before) =
            if trace_enabled {
                (
                    self.keyboard_sources.aggregate_ownership_count(code),
                    self.keyboard_sources
                        .aggregate_ownership_count(KEY_LEFTMETA),
                    self.keyboard_sources
                        .aggregate_ownership_count(KEY_RIGHTMETA),
                )
            } else {
                (0, 0, 0)
            };
        let transition = if pressed {
            self.keyboard_sources.press(device, code)
        } else {
            self.keyboard_sources.release(device, code)
        };
        let modifiers_after = self.active_modifier_mask();
        if trace_enabled {
            let aggregate_owners_after = self.keyboard_sources.aggregate_ownership_count(code);
            let left_meta_owners_after = self
                .keyboard_sources
                .aggregate_ownership_count(KEY_LEFTMETA);
            let right_meta_owners_after = self
                .keyboard_sources
                .aggregate_ownership_count(KEY_RIGHTMETA);
            input_trace_log(|| {
                format!(
                    "event=keyboard_ledger device={} code={} key_name={} pressed={} aggregate_transition={} modifiers_before={modifiers_before:?} modifiers_after={modifiers_after:?} aggregate_owners_before={aggregate_owners_before} aggregate_owners_after={aggregate_owners_after} left_meta_pressed_before={} left_meta_pressed_after={} left_meta_owners_before={left_meta_owners_before} left_meta_owners_after={left_meta_owners_after} right_meta_pressed_before={} right_meta_pressed_after={} right_meta_owners_before={right_meta_owners_before} right_meta_owners_after={right_meta_owners_after}",
                    device.get(),
                    code,
                    linux_key_name(code),
                    pressed,
                    match transition {
                        KeyboardAggregateTransition::None => "none",
                        KeyboardAggregateTransition::Pressed => "pressed",
                        KeyboardAggregateTransition::Released => "released",
                    },
                    left_meta_owners_before != 0,
                    left_meta_owners_after != 0,
                    right_meta_owners_before != 0,
                    right_meta_owners_after != 0,
                )
            });
        }
        if transition == KeyboardAggregateTransition::None {
            if !pressed {
                self.release_suppressed_vt_switch_key(code);
            }
            return NativeInputEffect::default();
        }

        let modifier_family_released = !pressed
            && modifier_family_for_key(code).is_some_and(|family| {
                modifiers_before.contains(family) && !modifiers_after.contains(family)
            });
        let symbolic = if pressed {
            self.keyboard_symbolic_presses
                .capture(code, symbolic.unwrap_or_default());
            symbolic
        } else {
            self.keyboard_symbolic_presses.take(code)
        };
        self.route_logical_key_event(
            code,
            pressed,
            modifier_family_released,
            None,
            symbolic,
            now_ns,
        )
    }

    fn handle_keyboard_source_removed(
        &mut self,
        device: KeyboardDeviceId,
        now_ns: u64,
    ) -> NativeInputEffect {
        // Keys lifted by an unplug are not a Super tap.
        self.binding_manager.cancel_super_tap();
        let modifiers_before = self.active_modifier_mask();
        let trace_enabled = input_trace_enabled();
        let (left_meta_owners_before, right_meta_owners_before) = if trace_enabled {
            (
                self.keyboard_sources
                    .aggregate_ownership_count(KEY_LEFTMETA),
                self.keyboard_sources
                    .aggregate_ownership_count(KEY_RIGHTMETA),
            )
        } else {
            (0, 0)
        };
        let released = self.keyboard_sources.remove_source(device);
        let modifiers_after = self.active_modifier_mask();
        if trace_enabled {
            let left_meta_owners_after = self
                .keyboard_sources
                .aggregate_ownership_count(KEY_LEFTMETA);
            let right_meta_owners_after = self
                .keyboard_sources
                .aggregate_ownership_count(KEY_RIGHTMETA);
            input_trace_log(|| {
                format!(
                    "event=keyboard_source_removed device={} modifiers_before={modifiers_before:?} modifiers_after={modifiers_after:?} super_before={} super_after={} logical_meta_left_before={} logical_meta_right_before={} logical_meta_left_after={} logical_meta_right_after={} left_meta_owners_before={left_meta_owners_before} left_meta_owners_after={left_meta_owners_after} right_meta_owners_before={right_meta_owners_before} right_meta_owners_after={right_meta_owners_after} released_keys={released:?} modifier_families_released={}",
                    device.get(),
                    modifiers_before.contains(ModifierMask::SUPER),
                    modifiers_after.contains(ModifierMask::SUPER),
                    left_meta_owners_before != 0,
                    right_meta_owners_before != 0,
                    left_meta_owners_after != 0,
                    right_meta_owners_after != 0,
                    modifier_families_released(modifiers_before, modifiers_after),
                )
            });
        }
        let mut effect = NativeInputEffect::default();

        // Removal snapshots both sides of the whole ledger mutation. If this
        // source owned both left and right keys in a family, attach the one
        // family transition to the last released key from that family.
        let mut last_modifier_release_keys = [None; 4];
        for &code in &released {
            let Some(family) = modifier_family_for_key(code) else {
                continue;
            };
            if modifiers_before.contains(family) && !modifiers_after.contains(family) {
                if let Some(index) = modifier_family_index(family) {
                    last_modifier_release_keys[index] = Some(code);
                }
            }
        }

        for code in released {
            let modifier_family_released = modifier_family_for_key(code)
                .and_then(modifier_family_index)
                .is_some_and(|index| last_modifier_release_keys[index] == Some(code));
            #[cfg(test)]
            if modifier_family_released && let Some(family) = modifier_family_for_key(code) {
                self.source_removal_modifier_release_routes
                    .push((code, family));
            }
            let symbolic = self.keyboard_symbolic_presses.take(code);
            effect.append(self.route_logical_key_event(
                code,
                false,
                modifier_family_released,
                Some(modifiers_before),
                symbolic,
                now_ns,
            ));
        }
        effect
    }

    fn route_logical_key_event(
        &mut self,
        code: u16,
        pressed: bool,
        modifier_family_released: bool,
        modifiers_for_bindings: Option<ModifierMask>,
        symbolic: Option<KeyboardSymbolicSnapshot>,
        now_ns: u64,
    ) -> NativeInputEffect {
        let mut effect = NativeInputEffect::default();
        let current_state_action =
            effect.record_keyboard_physical_event(NativeKeyboardEvent::new(code, pressed));

        let modifiers = self.active_modifier_mask();
        self.keyboard_repeat.cancel_if_modifiers_changed(modifiers);
        // The pointer sequence remains compositor-owned until physical button-up,
        // but its move/resize interaction ends on loss of a required modifier.
        if modifier_family_released {
            for state in &mut self.pressed_pointer_buttons {
                if state.interaction_modifiers.is_some_and(|required| !modifiers.contains(required)) {
                    state.interaction_modifiers = None;
                    effect.window_actions.push(NativeWindowAction::EndModifierInteraction {
                        trigger_button: state.button,
                    });
                    effect.request_visual_redraw();
                }
            }
        }
        if !is_keyboard_modifier(code) {
            if pressed
                || self
                    .keyboard_repeat
                    .active()
                    .is_some_and(|active| active.code == code)
            {
                self.keyboard_repeat.cancel();
            }
        }

        if !pressed && self.release_suppressed_vt_switch_key(code) {
            return effect;
        }
        if self.greeter_mode {
            // Preserve physical recovery VT switching but never dispatch desktop shortcuts.
            if pressed && modifiers.contains(ModifierMask::CTRL) && modifiers.contains(ModifierMask::ALT)
                && let Some(vt)=vt_number_for_function_key(code) {
                effect.vt_switch=Some(vt);
                self.suppress_vt_switch_key(code);
                self.clear_pressed_state_for_session_switch_with_effect(&mut effect);
            }else{self.forward_client_key(code,pressed,&mut effect,Some(current_state_action));}
            return effect;
        }

        // A combination being recorded reaches Settings whole, modifiers first.
        let recording = self.recording_shortcut();
        let inhibited = self.keyboard_shortcuts_inhibited || recording;

        // Any other key while Super is down turns the tap into a chord.
        if pressed && !is_super_key(code) {
            self.binding_manager.cancel_super_tap();
        }

        if is_shift_key(code) {
            if modifier_family_released
                && let AstreaBindingMatch::Consumed { action, phase, .. } = self
                    .binding_manager
                    .handle_modifier_release(ModifierMask::SHIFT)
            {
                self.apply_binding_action(action, phase, None, &mut effect);
            }
            self.forward_client_key(code, pressed, &mut effect, Some(current_state_action));
            return effect;
        }

        if is_alt_key(code) {
            self.set_deferred_modifier_pressed(code, pressed);
            let reconciled_release = self.reconcile_forwarded_deferred_modifier_key(
                code,
                pressed,
                current_state_action,
                &mut effect,
            );
            if modifier_family_released
                && let AstreaBindingMatch::Consumed { action, phase, .. } = self
                    .binding_manager
                    .handle_modifier_release(ModifierMask::ALT)
            {
                self.apply_binding_action(action, phase, None, &mut effect);
                return effect;
            }
            if !reconciled_release && inhibited && pressed {
                self.forward_deferred_modifier_key(code, &mut effect, Some(current_state_action));
            }
            return effect;
        }

        if is_super_key(code) {
            if pressed {
                let other_modifier_held = [ModifierMask::ALT, ModifierMask::SHIFT, ModifierMask::CTRL]
                    .into_iter()
                    .any(|family| modifiers.contains(family));
                self.binding_manager
                    .arm_super_tap(other_modifier_held, inhibited);
            }
            self.set_deferred_modifier_pressed(code, pressed);
            let reconciled_release = self.reconcile_forwarded_deferred_modifier_key(
                code,
                pressed,
                current_state_action,
                &mut effect,
            );
            if modifier_family_released
                && let AstreaBindingMatch::Consumed { action, phase, .. } = self
                    .binding_manager
                    .handle_modifier_release(ModifierMask::SUPER)
            {
                self.apply_binding_action(action, phase, None, &mut effect);
            }
            if !reconciled_release && inhibited && pressed {
                self.forward_deferred_modifier_key(code, &mut effect, Some(current_state_action));
            }
            return effect;
        }

        if is_control_key(code) {
            if modifier_family_released
                && let AstreaBindingMatch::Consumed { action, phase, .. } = self
                    .binding_manager
                    .handle_modifier_release(ModifierMask::CTRL)
            {
                self.apply_binding_action(action, phase, None, &mut effect);
            }
            if pressed {
                if !self.forwarded_control_keys.contains(&code) {
                    self.forwarded_control_keys.push(code);
                    effect.forward_keyboard_event(
                        NativeKeyboardEvent::new(code, true),
                        Some(current_state_action),
                    );
                    effect.request_redraw();
                }
            } else if self.release_forwarded_control_key(code) {
                effect.forward_keyboard_event(
                    NativeKeyboardEvent::new(code, false),
                    Some(current_state_action),
                );
                effect.request_redraw();
            }
            return effect;
        }

        if pressed
            && self.active_modifier_mask().contains(ModifierMask::CTRL)
            && self.active_modifier_mask().contains(ModifierMask::ALT)
            && let Some(vt) = vt_number_for_function_key(code)
        {
            effect.vt_switch = Some(vt);
            self.suppress_vt_switch_key(code);
            self.clear_pressed_state_for_session_switch_with_effect(&mut effect);
            return effect;
        }

        let binding_modifiers = modifiers_for_bindings.unwrap_or(modifiers);
        match self.binding_manager.handle_keyboard_key(
            binding_modifiers,
            code,
            symbolic,
            pressed,
            false,
            inhibited,
        ) {
            AstreaBindingMatch::Consumed {
                binding,
                action,
                phase,
                repeat,
                inhibition,
            } => {
                if pressed
                    && repeat == RepeatPolicy::Enabled
                    && let Some(binding) = binding
                {
                    self.keyboard_repeat
                        .arm(binding, code, modifiers, inhibition, now_ns);
                }
                self.apply_binding_action(action, phase, None, &mut effect);
                return effect;
            }
            AstreaBindingMatch::Pass => {}
        }
        if recording && pressed {
            self.record_shortcut(false);
        }

        if inhibited {
            self.replay_deferred_modifiers(&mut effect);
            self.forward_client_key(code, pressed, &mut effect, Some(current_state_action));
            return effect;
        }

        if pressed {
            self.replay_deferred_modifiers(&mut effect);
        }
        self.forward_client_key(code, pressed, &mut effect, Some(current_state_action));
        effect
    }

    #[cfg(test)]
    pub(crate) fn handle_key_event(&mut self, code: u16, value: i32) -> NativeInputEffect {
        let device = KeyboardDeviceId::from_raw(1).expect("test keyboard id is nonzero");
        self.handle_keyboard_key_event(device, code, value != 0, None, 0)
    }

    #[cfg(test)]
    pub(crate) fn handle_key_event_at(
        &mut self,
        code: u16,
        pressed: bool,
        now_ns: u64,
    ) -> NativeInputEffect {
        let device = KeyboardDeviceId::from_raw(1).expect("test keyboard id is nonzero");
        self.handle_keyboard_key_event(device, code, pressed, None, now_ns)
    }

    #[cfg(test)]
    pub(crate) fn handle_key_event_from(
        &mut self,
        device: KeyboardDeviceId,
        code: u16,
        value: i32,
    ) -> NativeInputEffect {
        self.handle_keyboard_key_event(device, code, value != 0, None, 0)
    }

    #[cfg(test)]
    pub(crate) fn handle_key_event_from_at(
        &mut self,
        device: KeyboardDeviceId,
        code: u16,
        pressed: bool,
        now_ns: u64,
    ) -> NativeInputEffect {
        self.handle_keyboard_key_event(device, code, pressed, None, now_ns)
    }

    #[cfg(test)]
    pub(crate) fn keyboard_key_is_logically_pressed(&self, code: u16) -> bool {
        self.keyboard_sources.is_logically_pressed(code)
    }

    pub(crate) fn keyboard_repeat_deadline_ns(&self) -> Option<u64> {
        self.keyboard_repeat.deadline_ns()
    }

    pub(crate) fn keyboard_repeat_due(&self, now_ns: u64) -> bool {
        self.keyboard_repeat.due(now_ns)
    }

    pub(crate) fn keyboard_repeat_generation(&self) -> u64 {
        self.keyboard_repeat.generation()
    }

    pub(crate) fn set_system_action_capabilities(
        &mut self,
        capabilities: crate::system_action::AstreaSystemActionCapabilities,
    ) -> bool {
        let changed = self.binding_manager.set_system_capabilities(capabilities);
        if changed
            && self.keyboard_repeat.active().is_some_and(|active| {
                !self
                    .binding_manager
                    .repeat_binding_available(active.binding)
            })
        {
            self.keyboard_repeat.cancel();
        }
        changed
    }

    pub(crate) const fn system_action_capability_count(&self) -> u32 {
        self.binding_manager.system_capability_count()
    }

    pub(crate) fn update_keyboard_repeat_config(
        &mut self,
        config: KeyboardRepeatConfig,
        now_ns: u64,
    ) {
        self.keyboard_repeat.update_config(config, now_ns);
    }

    pub(crate) fn set_shortcuts(
        &mut self,
        configuration: &oblivion_one::shortcut_control::ShortcutConfiguration,
    ) {
        self.keyboard_repeat.cancel();
        self.binding_manager.set_shortcuts(configuration);
    }

    /// Lets the next key combination through to the focused window instead of
    /// running a shortcut. Ends with that key or after a few seconds, so an
    /// app that never ends it cannot keep the shortcuts off.
    pub(crate) fn record_shortcut(&mut self, recording: bool) {
        self.keyboard_repeat.cancel();
        self.shortcut_recording_until =
            recording.then(|| std::time::Instant::now() + SHORTCUT_RECORDING_LIMIT);
        self.binding_manager.set_recording(recording);
    }

    fn recording_shortcut(&mut self) -> bool {
        let recording = self
            .shortcut_recording_until
            .is_some_and(|until| std::time::Instant::now() < until);
        if !recording && self.shortcut_recording_until.is_some() {
            self.record_shortcut(false);
        }
        recording
    }

    pub(crate) fn clear_keyboard_repeat(&mut self) {
        self.keyboard_repeat.cancel();
    }

    pub(crate) fn keyboard_repeat_symbolic_keycode(&self) -> Option<u16> {
        let active = self.keyboard_repeat.active()?;
        self.binding_manager
            .repeat_binding_requires_symbolic_translation(active.binding)
            .then_some(active.code)
    }

    #[cfg(test)]
    pub(crate) fn service_keyboard_repeat(&mut self, now_ns: u64) -> NativeInputEffect {
        self.service_keyboard_repeat_with_symbolic(now_ns, None)
    }

    fn service_keyboard_repeat_with_symbolic(
        &mut self,
        now_ns: u64,
        symbolic: Option<KeyboardSymbolicSnapshot>,
    ) -> NativeInputEffect {
        if !self.keyboard_repeat.due(now_ns) {
            return NativeInputEffect::default();
        }
        let Some(active) = self.keyboard_repeat.active() else {
            return NativeInputEffect::default();
        };
        if active.repeat != RepeatPolicy::Enabled
            || !self.keyboard_sources.is_logically_pressed(active.code)
            || self.active_modifier_mask() != active.physical_modifiers
            || (self.keyboard_shortcuts_inhibited && active.inhibition == InhibitionPolicy::Respect)
        {
            self.keyboard_repeat.cancel();
            return NativeInputEffect::default();
        }

        let mut effect = NativeInputEffect::default();
        match self.binding_manager.match_repeat_binding(
            active.binding,
            active.code,
            active.physical_modifiers,
            symbolic,
            self.keyboard_shortcuts_inhibited,
        ) {
            Some(AstreaBindingMatch::Consumed {
                binding: Some(binding),
                action,
                phase,
                repeat,
                inhibition,
            }) if binding == active.binding
                && repeat == RepeatPolicy::Enabled
                && inhibition == active.inhibition =>
            {
                self.apply_binding_action(action, phase, None, &mut effect);
                self.keyboard_repeat.schedule_after_fire(now_ns);
            }
            Some(AstreaBindingMatch::Consumed { .. }) | Some(AstreaBindingMatch::Pass) | None => {
                self.keyboard_repeat.cancel();
            }
        }
        effect
    }

    #[cfg(test)]
    pub(crate) fn service_keyboard_repeat_if_unchanged(
        &mut self,
        now_ns: u64,
        generation: u64,
    ) -> NativeInputEffect {
        if self.keyboard_repeat_generation() != generation {
            return NativeInputEffect::default();
        }
        self.service_keyboard_repeat_with_symbolic(now_ns, None)
    }

    pub(crate) fn service_keyboard_repeat_if_unchanged_with_symbolic(
        &mut self,
        now_ns: u64,
        generation: u64,
        symbolic: Option<KeyboardSymbolicSnapshot>,
    ) -> NativeInputEffect {
        if self.keyboard_repeat_generation() != generation {
            return NativeInputEffect::default();
        }
        self.service_keyboard_repeat_with_symbolic(now_ns, symbolic)
    }

    #[cfg(test)]
    pub(crate) fn active_keyboard_repeat(&self) -> Option<ActiveKeyboardRepeat> {
        self.keyboard_repeat.active()
    }

    pub(crate) fn handle_pointer_button(
        &mut self,
        button: u32,
        pressed: bool,
    ) -> NativeInputEffect {
        let mut effect = NativeInputEffect::default();
        if pressed {
            self.hot_corners.cancel();
            self.binding_manager.cancel_super_tap();
        }
        let sequence_owner_before = self.pointer_button_delivery(button);
        self.set_pointer_button_pressed(button, pressed);

        let modifiers = self.active_modifier_mask();
        let inhibited = self.keyboard_shortcuts_inhibited;
        let binding_match = self
            .binding_manager
            .handle_pointer_button(modifiers, button, pressed, inhibited);
        let binding_consumed = matches!(binding_match, AstreaBindingMatch::Consumed { .. });
        let (delivery, route_event) = if pressed {
            let delivery = sequence_owner_before.unwrap_or_else(|| {
                let delivery = if binding_consumed {
                    NativePointerButtonDelivery::Compositor
                } else {
                    NativePointerButtonDelivery::Client
                };
                self.pin_pointer_button_delivery(button, delivery);
                delivery
            });
            (delivery, delivery == NativePointerButtonDelivery::Client)
        } else {
            match sequence_owner_before {
                Some(delivery) => (delivery, true),
                None if !binding_consumed => (NativePointerButtonDelivery::Client, true),
                None => (NativePointerButtonDelivery::Client, false),
            }
        };
        let sequence_owner_after = self.pointer_button_delivery(button);
        let binding_result = if binding_consumed { "consumed" } else { "pass" };
        let delivery_name = delivery.as_str();
        let delivery_owner_name = if pressed {
            delivery_name
        } else {
            sequence_owner_before.map_or("unknown", NativePointerButtonDelivery::as_str)
        };
        let event_delivery_name = if route_event { delivery_name } else { "none" };
        input_trace_log(|| {
            format!(
                "event=pointer_binding button={button} button_name={} pressed={pressed} modifiers={modifiers:?} shortcut_inhibited={inhibited} binding_result={binding_result} binding_action={} sequence_owner_before={} sequence_owner_after={} delivery_owner={delivery_owner_name} press_owner={} release_binding_result={} release_delivery={event_delivery_name} cursor_x={} cursor_y={}",
                linux_pointer_button_name(button),
                match &binding_match {
                    AstreaBindingMatch::Consumed { action, .. } => format!("{action:?}"),
                    AstreaBindingMatch::Pass => "none".to_string(),
                },
                sequence_owner_before.map_or("unknown", NativePointerButtonDelivery::as_str),
                sequence_owner_after.map_or("unknown", NativePointerButtonDelivery::as_str),
                sequence_owner_before.map_or("unknown", NativePointerButtonDelivery::as_str),
                binding_result,
                self.cursor_x,
                self.cursor_y,
            )
        });
        resize_debug_log(|| {
            format!(
                "event=hardware_button button={} pressed={} modifiers={:?} binding_result={} binding_action={} delivery_owner={} event_routed={}",
                button,
                pressed,
                modifiers,
                binding_result,
                match &binding_match {
                    AstreaBindingMatch::Consumed { action, .. } => format!("{action:?}"),
                    AstreaBindingMatch::Pass => "none".to_string(),
                },
                delivery_owner_name,
                route_event,
            )
        });
        match binding_match {
            AstreaBindingMatch::Consumed { action, phase, .. } => {
                let interaction = matches!(self.binding_manager.action_catalog().action(action),
                    Some(BindingActionDefinition::BeginMove | BindingActionDefinition::BeginResize));
                // A repeated press cannot start a second grab or steal a client-owned sequence.
                if !interaction || (pressed && sequence_owner_before.is_none()) {
                    if interaction && modifiers != ModifierMask::EMPTY
                        && let Some(state) = self.pressed_pointer_buttons.iter_mut().find(|s| s.button == button)
                    {
                        state.interaction_modifiers = Some(modifiers);
                    }
                    self.apply_binding_action(action, phase, Some(button), &mut effect);
                }
            }
            AstreaBindingMatch::Pass => {}
        }

        if route_event {
            effect
                .pointer_buttons
                .push(NativePointerButtonEvent::new_at_with_delivery(
                    button,
                    pressed,
                    self.cursor_x,
                    self.cursor_y,
                    self.output_width,
                    self.output_height,
                    delivery,
                ));
            effect.request_redraw();
        }
        resize_debug_log(|| {
            format!(
                "event=effect_button button={} pressed={} delivery_owner={} event_routed={} window_actions={:?}",
                button, pressed, delivery_owner_name, route_event, effect.window_actions,
            )
        });
        trace_native_input_effect_actions(&effect);
        effect
    }

    pub(crate) fn pointer_buttons_held(&self) -> bool {
        !self.pressed_pointer_buttons.is_empty()
    }

    fn set_pointer_button_pressed(&mut self, button: u32, pressed: bool) {
        if pressed {
            if !self
                .pressed_pointer_buttons
                .iter()
                .any(|state| state.button == button)
            {
                self.pressed_pointer_buttons.push(PointerButtonPressState {
                    button,
                    delivery: None,
                    interaction_modifiers: None,
                });
            }
        } else {
            self.pressed_pointer_buttons
                .retain(|state| state.button != button);
        }
    }

    fn pointer_button_delivery(&self, button: u32) -> Option<NativePointerButtonDelivery> {
        self.pressed_pointer_buttons
            .iter()
            .find(|state| state.button == button)
            .and_then(|state| state.delivery)
    }

    fn pin_pointer_button_delivery(&mut self, button: u32, delivery: NativePointerButtonDelivery) {
        if let Some(state) = self
            .pressed_pointer_buttons
            .iter_mut()
            .find(|state| state.button == button)
            && state.delivery.is_none()
        {
            state.delivery = Some(delivery);
        }
    }

    pub(crate) fn is_pointer_button_pressed(&self, button: u32) -> bool {
        self.pressed_pointer_buttons
            .iter()
            .any(|state| state.button == button)
    }

    pub(crate) fn pressed_pointer_buttons_snapshot(&self) -> Vec<u32> {
        self.pressed_pointer_buttons
            .iter()
            .map(|state| state.button)
            .collect()
    }

    pub(crate) fn clear_pressed_pointer_buttons(&mut self) {
        self.pressed_pointer_buttons.clear();
    }

    pub(crate) fn observe_hot_corner_motion(&mut self, now_ns: u64, eligible: bool) {
        self.hot_corners.observe_motion(
            (self.cursor_x, self.cursor_y),
            (0, 0, self.output_width, self.output_height),
            &self.secondary_pointer_regions,
            now_ns,
            eligible && self.pressed_pointer_buttons.is_empty(),
        );
    }

    pub(crate) fn hot_corner_deadline_ns(&self) -> Option<u64> {
        self.hot_corners.deadline_ns()
    }

    pub(crate) fn hot_corner_due(&self, now_ns: u64) -> bool {
        self.hot_corner_deadline_ns()
            .is_some_and(|deadline| deadline <= now_ns)
    }

    pub(crate) fn take_hot_corner_action(&mut self, now_ns: u64) -> Option<HotCornerAction> {
        self.hot_corners.take_action(
            now_ns,
            (self.cursor_x, self.cursor_y),
            (0, 0, self.output_width, self.output_height),
            &self.secondary_pointer_regions,
        )
    }

    pub(crate) fn handle_pointer_motion(
        &mut self,
        sample: PointerMotionSample,
    ) -> NativeInputEffect {
        let mut effect = NativeInputEffect {
            pointer_motion_usec: Some(sample.timestamp_usec),
            ..NativeInputEffect::default()
        };
        let locked_at_start = self.pointer_constraint.locked();
        if let Some(relative) = sample.relative {
            effect.relative_motion = (!relative.is_zero()).then_some(relative);
            if !self.pointer_constraint.locked() {
                let proposed = self.clamp_to_pointer_layout(
                    self.cursor_x + relative.dx,
                    self.cursor_y + relative.dy,
                );
                let constrained = self.pointer_constraint.constrain_position(proposed);
                self.cursor_x = constrained.x;
                self.cursor_y = constrained.y;
            }
        }
        if let Some((x, y)) = sample.absolute
            && !self.pointer_constraint.locked()
        {
            let proposed = self.clamp_to_pointer_layout(x, y);
            let constrained = self.pointer_constraint.constrain_position(proposed);
            self.cursor_x = constrained.x;
            self.cursor_y = constrained.y;
        }
        if !self.pointer_constraint.locked() {
            effect.pointer_motion = Some((self.cursor_x, self.cursor_y));
        }
        if !self.pointer_constraint.locked() {
            effect.mark_cursor_moved(self.cursor_x, self.cursor_y);
        }
        native_pointer_debug_log_lazy(|| {
            format!(
                "pointer.motion native epoch={:?} constraint={:?} timestamp_usec={} locked={} absolute_updated={} relative=({},{}) cursor=({},{})",
                self.debug_input_epoch,
                self.debug_constraint_id,
                sample.timestamp_usec,
                locked_at_start,
                effect.pointer_motion.is_some(),
                sample.relative.map(|relative| relative.dx).unwrap_or(0.0),
                sample.relative.map(|relative| relative.dy).unwrap_or(0.0),
                self.cursor_x,
                self.cursor_y
            )
        });
        effect
    }

    #[cfg(test)]
    pub(crate) fn handle_pointer_motion_delta(&mut self, dx: f64, dy: f64) -> NativeInputEffect {
        self.handle_pointer_motion(PointerMotionSample::relative(
            0,
            RelativeMotion::accelerated_only(dx, dy),
        ))
    }

    #[cfg(test)]
    pub(crate) fn handle_pointer_axis(
        &mut self,
        horizontal: f64,
        vertical: f64,
    ) -> NativeInputEffect {
        self.handle_pointer_axis_frame(PointerAxisFrame::unknown(0, horizontal, vertical))
    }

    pub(crate) fn handle_pointer_axis_frame(
        &mut self,
        frame: PointerAxisFrame,
    ) -> NativeInputEffect {
        self.binding_manager.cancel_super_tap();
        let mut effect = NativeInputEffect {
            pointer_axis: Some(frame),
            ..Default::default()
        };
        effect.request_redraw();
        effect
    }

    pub(crate) fn release_forwarded_control_key(&mut self, code: u16) -> bool {
        let Some(index) = self
            .forwarded_control_keys
            .iter()
            .position(|forwarded| *forwarded == code)
        else {
            return false;
        };
        self.forwarded_control_keys.swap_remove(index);
        true
    }

    fn forward_deferred_modifier_key(
        &mut self,
        code: u16,
        effect: &mut NativeInputEffect,
        current_state_action: Option<usize>,
    ) {
        if self.forwarded_deferred_modifier_keys.contains(&code) {
            return;
        }
        self.forwarded_deferred_modifier_keys.push(code);
        let event = NativeKeyboardEvent::new(code, true);
        if current_state_action.is_some() {
            effect.forward_keyboard_event(event, current_state_action);
        } else {
            effect.forward_keyboard_event_client_only(event);
        }
        effect.request_redraw();
    }

    fn forward_client_key(
        &mut self,
        code: u16,
        pressed: bool,
        effect: &mut NativeInputEffect,
        current_state_action: Option<usize>,
    ) {
        if pressed {
            if !self.forwarded_client_keys.contains(&code) {
                self.forwarded_client_keys.push(code);
            }
            effect
                .forward_keyboard_event(NativeKeyboardEvent::new(code, true), current_state_action);
            effect.request_redraw();
            return;
        }
        let Some(index) = self
            .forwarded_client_keys
            .iter()
            .position(|forwarded| *forwarded == code)
        else {
            return;
        };
        self.forwarded_client_keys.swap_remove(index);
        effect.forward_keyboard_event(NativeKeyboardEvent::new(code, false), current_state_action);
        effect.request_redraw();
    }

    fn set_deferred_modifier_pressed(&mut self, code: u16, pressed: bool) {
        if pressed {
            if !self.pressed_deferred_modifier_keys.contains(&code) {
                self.pressed_deferred_modifier_keys.push(code);
            }
            return;
        }
        if let Some(index) = self
            .pressed_deferred_modifier_keys
            .iter()
            .position(|pressed_code| *pressed_code == code)
        {
            self.pressed_deferred_modifier_keys.swap_remove(index);
        }
    }

    fn release_forwarded_deferred_modifier_key(&mut self, code: u16) -> bool {
        let Some(index) = self
            .forwarded_deferred_modifier_keys
            .iter()
            .position(|forwarded| *forwarded == code)
        else {
            return false;
        };
        self.forwarded_deferred_modifier_keys.swap_remove(index);
        true
    }

    fn reconcile_forwarded_deferred_modifier_key(
        &mut self,
        code: u16,
        pressed: bool,
        current_state_action: usize,
        effect: &mut NativeInputEffect,
    ) -> bool {
        if pressed || !self.release_forwarded_deferred_modifier_key(code) {
            return false;
        }
        effect.forward_keyboard_event(
            NativeKeyboardEvent::new(code, false),
            Some(current_state_action),
        );
        effect.request_redraw();
        true
    }

    fn suppress_vt_switch_key(&mut self, code: u16) {
        if !self.suppressed_vt_switch_keys.contains(&code) {
            self.suppressed_vt_switch_keys.push(code);
        }
    }

    fn release_suppressed_vt_switch_key(&mut self, code: u16) -> bool {
        let Some(index) = self
            .suppressed_vt_switch_keys
            .iter()
            .position(|suppressed| *suppressed == code)
        else {
            return false;
        };
        self.suppressed_vt_switch_keys.swap_remove(index);
        true
    }

    fn replay_deferred_modifiers(&mut self, effect: &mut NativeInputEffect) {
        for code in self.pressed_deferred_modifier_keys.clone() {
            self.forward_deferred_modifier_key(code, effect, None);
        }
    }

    pub(crate) fn active_modifier_mask(&self) -> ModifierMask {
        let mut mask = ModifierMask::EMPTY;
        if self.keyboard_sources.is_logically_pressed(KEY_LEFTALT)
            || self.keyboard_sources.is_logically_pressed(KEY_RIGHTALT)
        {
            mask = mask | ModifierMask::ALT;
        }
        if self.keyboard_sources.is_logically_pressed(KEY_LEFTSHIFT)
            || self.keyboard_sources.is_logically_pressed(KEY_RIGHTSHIFT)
        {
            mask = mask | ModifierMask::SHIFT;
        }
        if self.keyboard_sources.is_logically_pressed(KEY_LEFTMETA)
            || self.keyboard_sources.is_logically_pressed(KEY_RIGHTMETA)
        {
            mask = mask | ModifierMask::SUPER;
        }
        if self.keyboard_sources.is_logically_pressed(KEY_LEFTCTRL)
            || self.keyboard_sources.is_logically_pressed(KEY_RIGHTCTRL)
        {
            mask = mask | ModifierMask::CTRL;
        }
        mask
    }

    #[cfg(test)]
    pub(crate) fn forwarded_key_ledger_is_empty(&self) -> bool {
        self.forwarded_control_keys.is_empty()
            && self.forwarded_client_keys.is_empty()
            && self.forwarded_deferred_modifier_keys.is_empty()
    }

    fn apply_binding_action(
        &mut self,
        action: BindingActionId,
        phase: AstreaShortcutPhase,
        trigger_button: Option<u32>,
        effect: &mut NativeInputEffect,
    ) {
        let action_id = action;
        let Some(action) = self.binding_manager.action_catalog().action(action_id) else {
            return;
        };
        match action {
            BindingActionDefinition::ExitCompositor => {
                effect.exit_requested = true;
            }
            BindingActionDefinition::CloseActiveWindow => {
                effect
                    .window_actions
                    .push(NativeWindowAction::CloseActiveWindow);
                effect.request_visual_redraw();
            }
            BindingActionDefinition::ToggleFullscreen => {
                effect
                    .window_actions
                    .push(NativeWindowAction::ToggleFullscreen);
                effect.request_visual_redraw();
            }
            BindingActionDefinition::ToggleFocusedWindowLayout => {
                effect
                    .window_actions
                    .push(NativeWindowAction::ToggleFocusedWindowLayout);
                effect.request_visual_redraw();
            }
            BindingActionDefinition::ToggleDesktopReveal => {
                effect
                    .window_actions
                    .push(NativeWindowAction::ToggleDesktopReveal);
                effect.request_visual_redraw();
            }
            BindingActionDefinition::ToggleWorkspaceOverview { application } => {
                effect
                    .window_actions
                    .push(NativeWindowAction::ToggleWorkspaceOverview {
                        application: *application,
                    });
                effect.request_visual_redraw();
            }
            BindingActionDefinition::SwitchWorkspace(workspace) => {
                effect
                    .window_actions
                    .push(NativeWindowAction::SwitchWorkspace(*workspace));
                effect.request_visual_redraw();
            }
            BindingActionDefinition::MoveFocusedWindowToWorkspace(workspace) => {
                effect
                    .window_actions
                    .push(NativeWindowAction::MoveFocusedWindowToWorkspace(*workspace));
                effect.request_visual_redraw();
            }
            BindingActionDefinition::ToggleSpecialWorkspace(special) => {
                effect
                    .window_actions
                    .push(NativeWindowAction::ToggleSpecialWorkspace(*special));
                effect.request_visual_redraw();
            }
            BindingActionDefinition::MoveFocusedWindowToOrFromSpecialWorkspace(special) => {
                effect
                    .window_actions
                    .push(NativeWindowAction::MoveFocusedWindowToOrFromSpecialWorkspace(*special));
                effect.request_visual_redraw();
            }
            BindingActionDefinition::LockSession
            | BindingActionDefinition::AgentConfirm
            | BindingActionDefinition::AgentStop
            | BindingActionDefinition::LaunchCommand(_)
            | BindingActionDefinition::LaunchDefaultApp { .. }
            | BindingActionDefinition::LaunchSessionCommand { .. }
            | BindingActionDefinition::EmitShortcut { .. }
            | BindingActionDefinition::SystemAction(_) => {
                effect
                    .binding_action_invocations
                    .push(BindingActionInvocation {
                        action: action_id,
                        phase,
                    });
            }
            BindingActionDefinition::BeginMove => {
                effect.window_actions.push(NativeWindowAction::BeginMove {
                    x: self.cursor_x,
                    y: self.cursor_y,
                    trigger_button,
                });
                effect.request_visual_redraw();
            }
            BindingActionDefinition::BeginResize => {
                effect.window_actions.push(NativeWindowAction::BeginResize {
                    x: self.cursor_x,
                    y: self.cursor_y,
                    trigger_button,
                });
                effect.request_visual_redraw();
            }
        }
    }

    fn clear_pressed_state_for_session_switch_with_effect(
        &mut self,
        effect: &mut NativeInputEffect,
    ) {
        for code in self.keyboard_sources.logical_pressed_keys() {
            let _ = effect.record_keyboard_physical_event(NativeKeyboardEvent::new(code, false));
        }
        self.clear_pressed_state_for_session_switch();
    }

    pub(crate) fn clear_pressed_state_for_session_switch(&mut self) {
        self.clear_keyboard_repeat();
        self.hot_corners.cancel();
        self.keyboard_sources.clear();
        self.keyboard_symbolic_presses.clear();
        self.forwarded_control_keys.clear();
        self.forwarded_client_keys.clear();
        self.pressed_deferred_modifier_keys.clear();
        self.forwarded_deferred_modifier_keys.clear();
        self.suppressed_vt_switch_keys.clear();
        self.clear_pressed_pointer_buttons();
        self.pointer_constraint = NativePointerConstraintState::None;
    }
}

pub(crate) fn is_shift_key(code: u16) -> bool {
    matches!(code, KEY_LEFTSHIFT | KEY_RIGHTSHIFT)
}

pub(crate) fn is_alt_key(code: u16) -> bool {
    matches!(code, KEY_LEFTALT | KEY_RIGHTALT)
}

pub(crate) fn is_super_key(code: u16) -> bool {
    matches!(code, KEY_LEFTMETA | KEY_RIGHTMETA)
}

pub(crate) fn is_control_key(code: u16) -> bool {
    matches!(code, KEY_LEFTCTRL | KEY_RIGHTCTRL)
}

fn is_keyboard_modifier(code: u16) -> bool {
    is_shift_key(code) || is_control_key(code) || is_alt_key(code) || is_super_key(code)
}

fn modifier_family_for_key(code: u16) -> Option<ModifierMask> {
    if is_shift_key(code) {
        Some(ModifierMask::SHIFT)
    } else if is_control_key(code) {
        Some(ModifierMask::CTRL)
    } else if is_alt_key(code) {
        Some(ModifierMask::ALT)
    } else if is_super_key(code) {
        Some(ModifierMask::SUPER)
    } else {
        None
    }
}

fn modifier_family_index(family: ModifierMask) -> Option<usize> {
    if family == ModifierMask::ALT {
        Some(0)
    } else if family == ModifierMask::CTRL {
        Some(1)
    } else if family == ModifierMask::SHIFT {
        Some(2)
    } else if family == ModifierMask::SUPER {
        Some(3)
    } else {
        None
    }
}

pub(crate) fn is_pointer_button(code: u16) -> bool {
    matches!(code, BTN_LEFT | BTN_RIGHT | BTN_MIDDLE)
}

pub(crate) const fn vt_number_for_function_key(code: u16) -> Option<u8> {
    match code {
        KEY_F1 => Some(1),
        KEY_F2 => Some(2),
        KEY_F3 => Some(3),
        KEY_F4 => Some(4),
        KEY_F5 => Some(5),
        KEY_F6 => Some(6),
        KEY_F7 => Some(7),
        KEY_F8 => Some(8),
        KEY_F9 => Some(9),
        KEY_F10 => Some(10),
        KEY_F11 => Some(11),
        KEY_F12 => Some(12),
        _ => None,
    }
}
