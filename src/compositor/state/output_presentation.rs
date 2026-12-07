//! Per-output frame-batch ownership.
//!
//! Each native output head presents on its own vblank. The compositor keeps
//! one prepared and one submitted frame batch per output: the runtime enters
//! an output before running that head's presentation phase, which swaps the
//! output's batch slots into the legacy single-output slots every frame-batch
//! API already uses. Frame callbacks are captured only for surfaces whose
//! primary output (largest visible intersection, ties to the earliest
//! `OutputId`) is the presenting output; surfaces on no output follow the
//! native output. With a single logical output nothing is filtered.

use super::*;

use std::sync::{Arc, atomic::{AtomicU64, Ordering}};

impl VrrOwnerEpochs {
    fn epoch(&self, output: OutputId) -> Arc<AtomicU64> {
        self.epochs.borrow_mut().entry(output).or_default().clone()
    }
    fn invalidate(&self, output: OutputId) {
        if let Some(epoch) = self.epochs.borrow().get(&output) {
            epoch.fetch_add(1, Ordering::Release);
        }
    }
    pub(in crate::compositor) fn invalidate_all(&self) {
        for epoch in self.epochs.borrow().values() { epoch.fetch_add(1, Ordering::Release); }
    }
    fn retire(&self, output: OutputId) {
        if let Some(epoch) = self.epochs.borrow_mut().remove(&output) {
            epoch.fetch_add(1, Ordering::Release);
        }
    }
}

impl CompositorState {
    pub(in crate::compositor) fn vrr_owner_epoch_for_output(&self, output: OutputId) -> Arc<AtomicU64> {
        self.vrr_owner_epochs.epoch(output)
    }
    pub(in crate::compositor) fn invalidate_vrr_output_focus(&self, old: Option<OutputId>, new: Option<OutputId>) {
        match (old,new) {
            (Some(a),Some(b)) => {
                self.vrr_owner_epochs.invalidate(a);
                if a!=b { self.vrr_owner_epochs.invalidate(b); }
            }
            _ => self.vrr_owner_epochs.invalidate_all(),
        }
    }
    /// Union workspace assignment and known physical membership. Unknown
    /// roots conservatively invalidate all output tokens.
    fn vrr_scope_for_root(&self, root: u32) -> Option<HashSet<OutputId>> {
        let surface = root;
        let root = self.presentation_owner_root_for_surface(surface);
        let mut outputs = self.surface_output_memberships.get(&surface)
            .map(|membership| membership.physical_outputs.clone()).unwrap_or_default();
        if surface != root {
            if let Some(membership) = self.surface_output_memberships.get(&root) {
                outputs.extend(membership.physical_outputs.iter().copied());
            }
        }
        if let Some(output) = self.window_id_for_surface(root)
            .and_then(|id| self.workspace_owner_window_id(id))
            .and_then(|id| self.window(id))
            .and_then(|window| window.management)
            .and_then(|management| management.regular_workspace())
            .and_then(|workspace| self.workspace_manager.workspace_output(workspace)) {
            outputs.insert(output);
        }
        if outputs.is_empty() && self.logical_output_ids.len()==1 {
            outputs.extend(self.logical_output_ids.iter().copied());
        }
        (!outputs.is_empty()).then_some(outputs)
    }
    pub(in crate::compositor) fn invalidate_vrr_popup_changes(&self, previous: &[u32], next: &[u32]) {
        if previous == next { return; }
        for &surface in previous.iter().chain(next.iter()) {
            if previous.contains(&surface) == next.contains(&surface) { continue; }
            // A removed popup can no longer have reliable physical geometry.
            // If its old scope is unavailable, invalidate conservatively.
            if let Some(scope) = self.vrr_scope_for_root(surface) {
                for output in scope { self.vrr_owner_epochs.invalidate(output); }
            } else {
                self.vrr_owner_epochs.invalidate_all();
                return;
            }
        }
    }

    pub(in crate::compositor) fn invalidate_vrr_root(&self, root: u32) {
        if let Some(outputs) = self.vrr_scope_for_root(root) {
            for output in outputs { self.vrr_owner_epochs.invalidate(output); }
        } else { self.vrr_owner_epochs.invalidate_all(); }
    }
    pub(in crate::compositor) fn invalidate_vrr_focus_roots(&self, old: Option<u32>, new: u32) {
        let Some(mut outputs) = self.vrr_scope_for_root(new) else {
            self.vrr_owner_epochs.invalidate_all(); return;
        };
        if let Some(old) = old {
            let Some(old_outputs) = self.vrr_scope_for_root(old) else {
                self.vrr_owner_epochs.invalidate_all(); return;
            };
            outputs.extend(old_outputs);
        }
        if let Some(focused) = self.workspace_manager.focused_output() { outputs.insert(focused); }
        for output in outputs { self.vrr_owner_epochs.invalidate(output); }
    }
    pub(in crate::compositor) fn retire_vrr_output(&self, output: OutputId) {
        self.vrr_owner_epochs.retire(output);
    }
}

#[cfg(test)]
mod vrr_epoch_tests {
    use super::*;
    #[test]
    fn vrr_owner_epochs_isolate_outputs_and_retire_old_worker_tokens() {
        let epochs=VrrOwnerEpochs::default();
        let a=OutputId::from_raw(1).unwrap();
        let b=OutputId::from_raw(2).unwrap();
        let ea=epochs.epoch(a);
        let eb=epochs.epoch(b);
        epochs.invalidate(b);
        assert_eq!(ea.load(Ordering::Acquire),0);
        assert_eq!(eb.load(Ordering::Acquire),1);
        epochs.invalidate_all();
        assert_eq!(ea.load(Ordering::Acquire),1);
        assert_eq!(eb.load(Ordering::Acquire),2);
        epochs.retire(b);
        assert_eq!(eb.load(Ordering::Acquire),3);
        assert!(!Arc::ptr_eq(&eb,&epochs.epoch(b)));
    }
}

type OutputFrameSlots = (
    Option<CompositorFrameBatchId>,
    Option<CompositorFrameBatchId>,
);

impl CompositorState {
    /// Presentation key of an output: `None` is the native output.
    fn output_presentation_key(&self, output_id: OutputId) -> Option<OutputId> {
        (Some(output_id) != self.native_output_id).then_some(output_id)
    }

    pub(in crate::compositor) fn enter_output_presentation(&mut self, output_id: OutputId) {
        let key = self.output_presentation_key(output_id);
        if key == self.presenting_output {
            return;
        }
        let current: OutputFrameSlots = (
            self.legacy_prepared_frame_batch.take(),
            self.legacy_submitted_frame_batch.take(),
        );
        if current != (None, None) {
            self.parked_output_frame_slots
                .insert(self.presenting_output, current);
        }
        let (prepared, submitted) = self
            .parked_output_frame_slots
            .remove(&key)
            .unwrap_or_default();
        self.legacy_prepared_frame_batch = prepared;
        self.legacy_submitted_frame_batch = submitted;
        self.presenting_output = key;
    }

    /// Whether the presenting output's batch takes buffer releases. Releases
    /// stay with the native output so a second head cannot release a buffer
    /// the native head has not presented past.
    pub(in crate::compositor) fn presenting_output_owns_dmabuf_releases(&self) -> bool {
        self.presenting_output.is_none()
    }

    /// Live frame batches may be one prepared plus one submitted per output.
    pub(in crate::compositor) fn frame_batch_capacity(&self) -> usize {
        2 * self.logical_output_ids.len().max(1)
    }

    /// Logical layout rectangle `(x, y, width, height)` the presenting head
    /// shows, or `None` while a single logical output shows the whole scene.
    pub(in crate::compositor) fn presenting_output_viewport(&self) -> Option<(i32, i32, i32, i32)> {
        if !self.frame_callbacks_are_output_scoped() {
            return None;
        }
        let output_id = self.presenting_output.or(self.native_output_id)?;
        let output = self.logical_output(output_id)?;
        let (width, height) = output.logical_size();
        Some((output.position.0, output.position.1, width, height))
    }

    fn frame_callbacks_are_output_scoped(&self) -> bool {
        self.logical_output_ids.len() > 1
    }

    /// Presentation key of the output that owns `surface_id`'s frame work.
    fn surface_frame_output(&mut self, surface_id: u32) -> Option<OutputId> {
        let outputs = self
            .surface_output_memberships
            .get(&surface_id)
            .map(|membership| {
                let mut outputs = membership
                    .physical_outputs
                    .iter()
                    .copied()
                    .collect::<Vec<_>>();
                outputs.sort();
                outputs
            })
            .unwrap_or_default();
        let output = match outputs.as_slice() {
            [] => return None,
            [only] => *only,
            _ => {
                let rect = self.surface_layout_rect(surface_id);
                outputs
                    .iter()
                    .copied()
                    .max_by_key(|output_id| {
                        let area = rect
                            .zip(self.logical_outputs.get(output_id))
                            .map_or(0, |(rect, output)| {
                                logical_output_intersection_area(output, rect)
                            });
                        // Earlier OutputId wins ties: max_by_key keeps the last
                        // maximum, so order by (area, reversed position).
                        (area, std::cmp::Reverse(*output_id))
                    })
                    .expect("non-empty output list")
            }
        };
        self.output_presentation_key(output)
    }

    /// Takes the visible pending frame callbacks owned by the presenting output.
    pub(in crate::compositor) fn take_presenting_output_frame_callbacks(
        &mut self,
    ) -> Vec<wl_callback::WlCallback> {
        if !self.frame_callbacks_are_output_scoped() {
            self.visible_pending_frame_callback_count = 0;
            return std::mem::take(&mut self.visible_pending_frame_callbacks);
        }
        let callbacks = std::mem::take(&mut self.visible_pending_frame_callbacks);
        let mut taken = Vec::new();
        let mut kept = Vec::new();
        for callback in callbacks {
            let output = self
                .pending_frame_callback_surfaces
                .get(&callback.id())
                .copied()
                .and_then(|surface_id| self.surface_frame_output(surface_id));
            if output == self.presenting_output {
                taken.push(callback);
            } else {
                kept.push(callback);
            }
        }
        self.visible_pending_frame_callback_count = kept.len();
        self.visible_pending_frame_callbacks = kept;
        taken
    }
}

fn logical_output_intersection_area(output: &LogicalOutput, rect: (i64, i64, i64, i64)) -> i64 {
    let (left, top, right, bottom) = rect;
    let (x, y) = (i64::from(output.position.0), i64::from(output.position.1));
    let (width, height) = output.logical_size();
    let overlap_x = right.min(x + i64::from(width)) - left.max(x);
    let overlap_y = bottom.min(y + i64::from(height)) - top.max(y);
    overlap_x.max(0) * overlap_y.max(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use wayland_server::{Client, Display};

    struct Harness {
        display: Display<CompositorState>,
        client: Client,
        _peer: UnixStream,
        state: CompositorState,
        native: OutputId,
        second: OutputId,
    }

    impl Harness {
        fn new() -> Self {
            let display = Display::<CompositorState>::new().expect("display");
            let (server_end, peer) = UnixStream::pair().expect("client socket");
            let client = display
                .handle()
                .insert_client(server_end, Arc::new(()))
                .expect("client");
            let mut state = CompositorState::new(None);
            assert!(state.set_output_size(1920, 1080));
            let native = state.ensure_native_output_id().expect("native output");
            let second = state
                .add_logical_output(
                    &display.handle(),
                    LogicalOutput {
                        name: "HDMI-A-2".into(),
                        description: "test".into(),
                        position: (1920, 0),
                        size: crate::compositor::output::OutputSize::new(3840, 2160),
                        scale: crate::compositor::output::OutputScale::from_factor(2.0),
                        refresh: OutputRefreshRate::from_hz(60),
                        physical_size_mm: (0, 0),
                    },
                )
                .expect("second output");
            Self {
                display,
                client,
                _peer: peer,
                state,
                native,
                second,
            }
        }

        fn mapped_surface(&mut self, x: i32, width: u32) -> u32 {
            let surface = self.state.test_create_unmapped_surface_resource_at_version(
                &self.client,
                &self.display.handle(),
                6,
            );
            let surface_id = crate::compositor::state_data::compositor_surface_id(&surface);
            self.state.test_map_surface(
                surface_id,
                width,
                300,
                SurfacePlacement::absolute_root_at(x, 100),
            );
            surface_id
        }

        fn queue_callback(&mut self, surface_id: u32) -> wl_callback::WlCallback {
            let callback = self
                .client
                .create_resource::<wl_callback::WlCallback, (), CompositorState>(
                    &self.display.handle(),
                    1,
                    (),
                )
                .expect("callback");
            self.state
                .queue_frame_callbacks_for_surface(surface_id, vec![callback.clone()]);
            callback
        }
    }

    fn ids(callbacks: &[wl_callback::WlCallback]) -> HashSet<ObjectId> {
        callbacks.iter().map(|callback| callback.id()).collect()
    }

    #[test]
    fn frame_callbacks_follow_their_surface_primary_output() {
        let mut harness = Harness::new();
        let left = harness.mapped_surface(100, 400);
        let right = harness.mapped_surface(2200, 400);
        // 220 px on the native output, 180 px on the second: native owns it.
        let spanning = harness.mapped_surface(1700, 400);
        harness.state.reconcile_all_surface_output_memberships();
        let left_callback = harness.queue_callback(left);
        let right_callback = harness.queue_callback(right);
        let spanning_callback = harness.queue_callback(spanning);
        assert_eq!(harness.state.visible_pending_frame_callback_count, 3);

        harness.state.enter_output_presentation(harness.second);
        let second_taken = harness.state.take_visible_pending_frame_callbacks();
        assert_eq!(ids(&second_taken), ids(&[right_callback]));
        assert_eq!(harness.state.visible_pending_frame_callback_count, 2);

        harness.state.enter_output_presentation(harness.native);
        let native_taken = harness.state.take_visible_pending_frame_callbacks();
        assert_eq!(ids(&native_taken), ids(&[left_callback, spanning_callback]));
        assert_eq!(harness.state.visible_pending_frame_callback_count, 0);
    }

    #[test]
    fn single_output_takes_every_visible_callback() {
        let display = Display::<CompositorState>::new().expect("display");
        let (server_end, _peer) = UnixStream::pair().expect("client socket");
        let client = display
            .handle()
            .insert_client(server_end, Arc::new(()))
            .expect("client");
        let mut state = CompositorState::new(None);
        assert!(state.set_output_size(1920, 1080));
        let surface =
            state.test_create_unmapped_surface_resource_at_version(&client, &display.handle(), 6);
        let surface_id = crate::compositor::state_data::compositor_surface_id(&surface);
        // Off every output: still owned by the only (native) presentation.
        state.test_map_surface(
            surface_id,
            100,
            100,
            SurfacePlacement::absolute_root_at(5000, 5000),
        );
        let callback = client
            .create_resource::<wl_callback::WlCallback, (), CompositorState>(
                &display.handle(),
                1,
                (),
            )
            .expect("callback");
        state.queue_frame_callbacks_for_surface(surface_id, vec![callback.clone()]);
        assert_eq!(
            ids(&state.take_visible_pending_frame_callbacks()),
            ids(&[callback])
        );
    }

    #[test]
    fn entering_an_output_swaps_its_batch_slots() {
        let mut harness = Harness::new();
        let native_batch = CompositorFrameBatchId::new(std::num::NonZeroU64::new(1).unwrap());
        harness.state.enter_output_presentation(harness.native);
        harness.state.legacy_prepared_frame_batch = Some(native_batch);
        harness.state.enter_output_presentation(harness.second);
        assert_eq!(harness.state.legacy_prepared_frame_batch, None);
        assert_eq!(harness.state.legacy_submitted_frame_batch, None);
        harness.state.enter_output_presentation(harness.native);
        assert_eq!(
            harness.state.legacy_prepared_frame_batch,
            Some(native_batch)
        );
        assert!(harness.state.parked_output_frame_slots.is_empty());
    }

    #[test]
    fn frame_batch_capacity_scales_with_outputs() {
        let harness = Harness::new();
        assert_eq!(harness.state.frame_batch_capacity(), 4);
    }

    #[test]
    fn presenting_viewport_is_the_presenting_head_rect() {
        let mut harness = Harness::new();
        assert_eq!(
            harness.state.presenting_output_viewport(),
            Some((0, 0, 1920, 1080))
        );
        harness.state.enter_output_presentation(harness.second);
        assert_eq!(
            harness.state.presenting_output_viewport(),
            Some((1920, 0, 1920, 1080))
        );
        harness.state.enter_output_presentation(harness.native);
        assert_eq!(
            harness.state.presenting_output_viewport(),
            Some((0, 0, 1920, 1080))
        );
    }
}
