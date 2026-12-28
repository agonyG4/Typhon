use std::time::Instant;

use crate::gpu_residency::GpuMemoryPressure;

use super::super::metrics::EffectResourceMetrics;

impl super::EffectGlResourceCache {
    pub(crate) fn begin_scratch_activity_frame(&mut self) {
        self.pool.begin_scratch_activity_frame();
    }

    /// O(1) snapshot, without publishing or traversing resident textures.
    pub(crate) fn allocation_churn_counts(&self) -> (usize, usize) {
        (self.pool.allocation_count, self.pool.eviction_count)
    }

    pub(crate) fn metrics(&self) -> EffectResourceMetrics {
        let metrics = self.pool.metrics();
        if let Some(publisher) = &self.scratch_residency_publisher {
            publisher.publish(
                metrics.generation,
                metrics.active_scratch_count,
                metrics.active_scratch_bytes,
                metrics.reusable_scratch_count,
                metrics.reusable_scratch_bytes,
                metrics.scratch_residency,
            );
        }
        metrics
    }

    pub(crate) fn effect_scratch_residency_snapshot(
        &self,
    ) -> crate::gpu_residency::EffectScratchResidencyLiveSnapshot {
        self.metrics().scratch_residency_live_snapshot()
    }

    pub(crate) fn set_scratch_residency_publisher(
        &mut self,
        publisher: Option<
            std::sync::Arc<crate::gpu_residency::AtomicEffectScratchResidencySnapshot>,
        >,
    ) {
        self.scratch_residency_publisher = publisher;
        let _ = self.metrics();
    }

    /// Only adjust deadlines. GL destruction remains on the maintenance path.
    pub(crate) fn set_memory_pressure(&mut self, level: GpuMemoryPressure, now: Instant) {
        if self.pool.scratch_residency.set_memory_pressure(level, now) {
            let limit = now + self.pool.scratch_residency.cache_idle_delay(now);
            for deadline in self.cache_use_deadlines.values_mut() {
                *deadline = (*deadline).min(limit);
            }
        }
    }

    /// Track physical cache leases independently, not the output's frame clock.
    pub(crate) fn note_cache_texture_use(&mut self, id: u64, now: Instant) {
        self.cache_use_deadlines
            .insert(id, now + self.pool.scratch_residency.cache_idle_delay(now));
    }

    pub(crate) fn note_cache_binding_use(
        &mut self,
        binding: &super::GraphTextureBinding,
        now: Instant,
    ) {
        if let Some(deadline) = self.cache_use_deadlines.get_mut(&binding.id) {
            *deadline = now + self.pool.scratch_residency.cache_idle_delay(now);
        }
    }

    pub(crate) fn next_scratch_maintenance_deadline(&self) -> Option<Instant> {
        self.pool
            .next_scratch_maintenance_deadline()
            .into_iter()
            .chain(self.cache_use_deadlines.values().copied())
            .min()
    }

    fn expire_unused_cache_leases(&mut self, now: Instant) {
        let deadlines = &self.cache_use_deadlines;
        let expired = |id| deadlines.get(&id).is_some_and(|deadline| *deadline <= now);
        let checkpoints: Vec<_> = self
            .checkpoint_captures
            .iter()
            .filter(|(_, entry)| expired(entry.texture.id))
            .map(|(key, _)| key.clone())
            .collect();
        let outputs: Vec<_> = self
            .retained_outputs
            .iter()
            .filter(|(_, entry)| expired(entry.texture.id))
            .map(|(id, _)| *id)
            .collect();
        let backdrop = self
            .precomputed_backdrop
            .as_ref()
            .is_some_and(|(_, tex)| expired(tex.id));
        let any = !checkpoints.is_empty() || !outputs.is_empty() || backdrop;
        for key in checkpoints {
            self.evict_checkpoint_capture(&key);
        }
        for id in outputs {
            if let Some(entry) = self.retained_outputs.remove(&id) {
                let _ = self.release(entry.texture);
            }
        }
        if backdrop {
            self.clear_precomputed_backdrop();
        }
        // Returning a non-scratch lease marks it stale (epoch zero). Reclaim
        // only stale scratch, preserving the active effect's hot working set.
        if any {
            self.pool.scratch_residency.arm_warm_trim_now(now);
        }
    }

    pub(crate) fn maintain_scratch(&mut self, gl: &glow::Context, now: Instant) -> bool {
        if self
            .cache_use_deadlines
            .values()
            .any(|deadline| *deadline <= now)
        {
            self.expire_unused_cache_leases(now);
        }
        let Some(kind) = self.pool.scratch_residency.due_kind(now) else {
            return false;
        };
        let batch = self.pool.reclaim_scratch_batch(kind, now);
        for retired in &batch.retired {
            self.delete_effect_texture(gl, retired.id);
        }
        let _ = self.metrics();
        batch.more_eligible
    }
}

#[cfg(test)]
mod tests {
    use glow::HasContext;
    use std::time::{Duration, Instant};

    use super::super::{
        EffectGlResourceCache, EffectTextureFilter, EffectTextureFormat, EffectTextureKey,
        EffectWorkingSpace,
    };

    #[test]
    fn critical_pressure_shortens_cache_lease_without_deleting_live_gl_owners() {
        use super::super::{CachedCheckpointCapture, EffectTexturePurpose};
        use crate::gpu_residency::GpuMemoryPressure;
        let harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let mut cache = EffectGlResourceCache::new();
        let key = EffectTextureKey::new(
            16,
            16,
            EffectTextureFormat::Rgba8,
            EffectTextureFilter::Nearest,
            EffectWorkingSpace::OutputEncodedSrgb,
        );
        let checkpoint = cache
            .acquire_with_purpose(&harness.gl, key, EffectTexturePurpose::Checkpoint)
            .unwrap();
        let checkpoint_gl = cache.gl_textures[&checkpoint.id];
        cache.insert_checkpoint_capture(
            super::super::tests::sample_checkpoint_key(),
            CachedCheckpointCapture {
                texture: checkpoint.clone(),
                last_populated_frame_serial: Some(1),
            },
        );
        let life = cache.acquire_lifecycle(&harness.gl, key).unwrap();
        let life_gl = cache.gl_textures[&life.id];
        let now = Instant::now();
        cache.note_cache_texture_use(checkpoint.id, now);
        cache.set_memory_pressure(GpuMemoryPressure::Critical, now);
        assert_eq!(
            cache.next_scratch_maintenance_deadline(),
            Some(now + Duration::from_secs(1))
        );
        assert!(unsafe { harness.gl.is_texture(checkpoint_gl) });
        cache.maintain_scratch(&harness.gl, now + Duration::from_secs(1));
        assert!(!unsafe { harness.gl.is_texture(checkpoint_gl) });
        assert!(cache.pool.is_checked_out(life.id));
        assert!(unsafe { harness.gl.is_texture(life_gl) });
        cache.release(life).unwrap();
        cache.destroy(&harness.gl);
    }

    #[test]
    fn idle_cache_reclaims_checkpoints_and_preserves_lifecycle_leases() {
        use super::super::{CachedCheckpointCapture, EffectTexturePurpose};
        use std::time::{Duration, Instant};
        let harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let mut cache = EffectGlResourceCache::new();
        let key = EffectTextureKey::new(
            16,
            16,
            EffectTextureFormat::Rgba8,
            EffectTextureFilter::Nearest,
            EffectWorkingSpace::OutputEncodedSrgb,
        );
        let checkpoint = cache
            .acquire_with_purpose(&harness.gl, key, EffectTexturePurpose::Checkpoint)
            .unwrap();
        let checkpoint_gl = cache.gl_textures[&checkpoint.id];
        // The checkpoint is a persistent cache lease.
        let cache_key = super::super::tests::sample_checkpoint_key();
        cache.insert_checkpoint_capture(
            cache_key,
            CachedCheckpointCapture {
                texture: checkpoint.clone(),
                last_populated_frame_serial: Some(1),
            },
        );
        let lifecycle = cache.acquire_lifecycle(&harness.gl, key).unwrap();
        let lifecycle_gl = cache.gl_textures[&lifecycle.id];
        let now = Instant::now();
        cache.note_cache_texture_use(checkpoint.id, now);
        assert_eq!(
            cache.next_scratch_maintenance_deadline(),
            Some(now + Duration::from_secs(30))
        );
        cache.maintain_scratch(&harness.gl, now + Duration::from_secs(29));
        assert!(cache.pool.is_checked_out(checkpoint.id));
        cache.note_cache_texture_use(checkpoint.id, now + Duration::from_secs(29));
        cache.maintain_scratch(&harness.gl, now + Duration::from_secs(30));
        assert!(cache.pool.is_checked_out(checkpoint.id));
        cache.maintain_scratch(&harness.gl, now + Duration::from_secs(59));
        assert!(cache.checkpoint_captures.is_empty());
        assert!(!unsafe { harness.gl.is_texture(checkpoint_gl) });
        assert!(cache.pool.is_checked_out(lifecycle.id));
        assert!(unsafe { harness.gl.is_texture(lifecycle_gl) });
        assert_eq!(cache.next_scratch_maintenance_deadline(), None);
        cache.release(lifecycle).unwrap();
        cache.destroy(&harness.gl);
    }

    #[test]
    fn unused_checkpoint_expires_while_other_cache_binding_stays_hot() {
        use super::super::{CachedCheckpointCapture, EffectTexturePurpose, GraphTextureBinding};
        let harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let mut cache = EffectGlResourceCache::new();
        let key = EffectTextureKey::new(
            16,
            16,
            EffectTextureFormat::Rgba8,
            EffectTextureFilter::Nearest,
            EffectWorkingSpace::OutputEncodedSrgb,
        );
        let old = cache
            .acquire_with_purpose(&harness.gl, key, EffectTexturePurpose::Checkpoint)
            .unwrap();
        let hot = cache
            .acquire_with_purpose(&harness.gl, key, EffectTexturePurpose::Checkpoint)
            .unwrap();
        let old_gl = cache.gl_textures[&old.id];
        let hot_gl = cache.gl_textures[&hot.id];
        let checkpoint_key = super::super::tests::sample_checkpoint_key();
        cache.insert_checkpoint_capture(
            checkpoint_key.clone(),
            CachedCheckpointCapture {
                texture: old.clone(),
                last_populated_frame_serial: Some(1),
            },
        );
        cache.store_precomputed_backdrop(
            super::super::tests::precomputed_key((16, 16)),
            hot.clone(),
        );
        let now = Instant::now();
        cache.note_cache_texture_use(old.id, now);
        cache.note_cache_texture_use(hot.id, now);
        let binding = GraphTextureBinding::precomputed_backdrop_alias(hot.clone());
        cache.note_cache_binding_use(&binding, now + Duration::from_secs(29));
        cache.maintain_scratch(&harness.gl, now + Duration::from_secs(30));
        assert!(!cache.checkpoint_captures.contains_key(&checkpoint_key));
        assert!(!unsafe { harness.gl.is_texture(old_gl) });
        assert!(unsafe { harness.gl.is_texture(hot_gl) });
        assert!(cache.pool.is_checked_out(hot.id));
        assert_eq!(
            cache.next_scratch_maintenance_deadline(),
            Some(now + Duration::from_secs(59))
        );
        cache.maintain_scratch(&harness.gl, now + Duration::from_secs(59));
        assert!(!unsafe { harness.gl.is_texture(hot_gl) });
        assert!(cache.cache_use_deadlines.is_empty());
        cache.destroy(&harness.gl);
    }

    #[test]
    fn warm_and_cold_reclaim_delete_gl_textures_and_preserve_effect_fbos() {
        let harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let mut cache = EffectGlResourceCache::new();
        let make_key = |size| {
            EffectTextureKey::new(
                size,
                size,
                EffectTextureFormat::Rgba8,
                EffectTextureFilter::Nearest,
                EffectWorkingSpace::OutputEncodedSrgb,
            )
        };
        let stale = cache
            .acquire(&harness.gl, make_key(8))
            .expect("stale scratch texture realizes");
        let stale_gl = cache.gl_textures[&stale.id];
        cache
            .bind_render_target(&harness.gl, &stale)
            .expect("scratch FBO attaches the texture");
        cache
            .bind_lifecycle_composition_target(&harness.gl, &stale)
            .expect("lifecycle FBO attaches the texture");
        let scratch_fbo = cache.scratch_fbo;
        let lifecycle_fbo = cache.lifecycle_composition_fbo;
        cache.unbind_render_target(&harness.gl);
        cache.release(stale.clone()).expect("stale scratch returns");
        let warm_deadline = cache
            .next_scratch_maintenance_deadline()
            .expect("scratch use arms maintenance");

        for size in [9, 10] {
            cache.begin_scratch_activity_frame();
            let recent = cache
                .acquire(&harness.gl, make_key(size))
                .expect("recent scratch texture realizes");
            cache.release(recent).expect("recent scratch returns");
        }

        assert!(!cache.maintain_scratch(
            &harness.gl,
            warm_deadline + std::time::Duration::from_millis(1),
        ));
        assert!(!cache.gl_textures.contains_key(&stale.id));
        assert!(!unsafe { harness.gl.is_texture(stale_gl) });
        assert_eq!(cache.scratch_fbo, scratch_fbo);
        assert_eq!(cache.lifecycle_composition_fbo, lifecycle_fbo);
        assert!(cache.scratch_fbo_attachment.is_none());
        assert!(cache.lifecycle_composition_fbo_attachment.is_none());

        let recent = cache
            .acquire(&harness.gl, make_key(10))
            .expect("warm-protected scratch texture reuses");
        cache
            .bind_render_target(&harness.gl, &recent)
            .expect("scratch FBO reuses object");
        cache
            .bind_lifecycle_composition_target(&harness.gl, &recent)
            .expect("lifecycle-composition FBO reuses object");
        cache.unbind_render_target(&harness.gl);
        cache
            .bind_render_target(&harness.gl, &recent)
            .expect("scratch target reattaches after lifecycle FBO creation");
        unsafe {
            harness.gl.disable(glow::SCISSOR_TEST);
            harness.gl.disable(glow::BLEND);
            harness.gl.color_mask(true, true, true, true);
            harness.gl.clear_color(0.25, 0.5, 0.75, 1.0);
            harness.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        cache.unbind_render_target(&harness.gl);
        cache
            .bind_read_target(&harness.gl, &recent)
            .expect("read FBO lazily attaches current texture");
        let mut pixel = [0_u8; 4];
        unsafe {
            harness.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            harness.gl.read_pixels(
                0,
                0,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixel)),
            );
        }
        cache.unbind_render_target(&harness.gl);
        assert!((i16::from(pixel[0]) - 64).abs() <= 1);
        assert!((i16::from(pixel[1]) - 128).abs() <= 1);
        assert!((i16::from(pixel[2]) - 191).abs() <= 1);
        assert_eq!(pixel[3], 255);
        cache.release(recent).expect("warm scratch returns");

        let cached_gl_ids = cache.gl_textures.keys().copied().collect::<Vec<_>>();
        let cached_gl_textures = cached_gl_ids
            .iter()
            .map(|id| cache.gl_textures[id])
            .collect::<Vec<_>>();
        let cold_deadline = cache
            .next_scratch_maintenance_deadline()
            .expect("active scratch still has a cold-idle deadline");
        assert!(!cache.maintain_scratch(
            &harness.gl,
            cold_deadline + std::time::Duration::from_millis(1),
        ));
        assert_eq!(cache.pool.metrics().reusable_scratch_count, 0);
        for id in cached_gl_ids {
            assert!(!cache.gl_textures.contains_key(&id));
        }
        for texture in cached_gl_textures {
            assert!(!unsafe { harness.gl.is_texture(texture) });
        }
        let cold_snapshot = cache.effect_scratch_residency_snapshot();
        assert_eq!(cold_snapshot.reusable_count, 0);
        assert_eq!(cold_snapshot.reusable_bytes, 0);
        assert_eq!(cold_snapshot.policy.pool_current_estimated_bytes, 0);
        assert_eq!(cache.next_scratch_maintenance_deadline(), None);

        let cold_restart = cache
            .acquire(&harness.gl, make_key(10))
            .expect("cold restart texture allocates");
        let cold_gl = cache.gl_textures[&cold_restart.id];
        cache
            .bind_render_target(&harness.gl, &cold_restart)
            .expect("post-cold FBO reuses object");
        unsafe {
            harness.gl.disable(glow::SCISSOR_TEST);
            harness.gl.disable(glow::BLEND);
            harness.gl.color_mask(true, true, true, true);
            harness.gl.clear_color(0.25, 0.5, 0.75, 1.0);
            harness.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        cache.unbind_render_target(&harness.gl);
        cache
            .bind_read_target(&harness.gl, &cold_restart)
            .expect("post-cold read FBO reattaches current texture");
        let mut cold_pixel = [0_u8; 4];
        unsafe {
            harness.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            harness.gl.read_pixels(
                0,
                0,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut cold_pixel)),
            );
        }
        cache.unbind_render_target(&harness.gl);
        assert!((i16::from(cold_pixel[0]) - 64).abs() <= 1);
        assert!((i16::from(cold_pixel[1]) - 128).abs() <= 1);
        assert!((i16::from(cold_pixel[2]) - 191).abs() <= 1);
        assert_eq!(cold_pixel[3], 255);
        assert_eq!(cold_pixel, pixel);
        assert!(unsafe { harness.gl.is_texture(cold_gl) });
        cache
            .release(cold_restart.clone())
            .expect("cold scratch returns");
        let immediately_reused = cache
            .acquire(&harness.gl, make_key(10))
            .expect("second cold activation reuses");
        assert_eq!(immediately_reused.id, cold_restart.id);
        cache
            .release(immediately_reused)
            .expect("reused cold scratch returns");
        cache.destroy(&harness.gl);
    }

    #[test]
    fn partial_cold_maintenance_rearms_once_after_a_bounded_batch() {
        let harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let mut cache = EffectGlResourceCache::new();
        let make_key = |size| {
            EffectTextureKey::new(
                size,
                size,
                EffectTextureFormat::Rgba8,
                EffectTextureFilter::Nearest,
                EffectWorkingSpace::OutputEncodedSrgb,
            )
        };
        for size in 4..22 {
            let texture = cache
                .acquire(&harness.gl, make_key(size))
                .expect("scratch texture realizes");
            cache.release(texture).expect("scratch texture returns");
        }

        let warm_deadline = cache
            .next_scratch_maintenance_deadline()
            .expect("scratch activity arms maintenance");
        assert!(!cache.maintain_scratch(
            &harness.gl,
            warm_deadline + std::time::Duration::from_millis(1),
        ));
        let cold_deadline = cache
            .next_scratch_maintenance_deadline()
            .expect("cold-idle deadline remains after warm convergence");
        let first_batch_at = cold_deadline + std::time::Duration::from_millis(1);

        assert!(cache.maintain_scratch(&harness.gl, first_batch_at));
        assert_eq!(cache.pool.metrics().reusable_scratch_count, 2);
        let continuation_deadline = cache
            .next_scratch_maintenance_deadline()
            .expect("partial cold trim rearms one continuation");
        assert_eq!(
            continuation_deadline,
            first_batch_at + std::time::Duration::from_millis(5)
        );

        assert!(!cache.maintain_scratch(&harness.gl, continuation_deadline));
        assert_eq!(cache.pool.metrics().reusable_scratch_count, 0);
        assert_eq!(cache.next_scratch_maintenance_deadline(), None);
        cache.destroy(&harness.gl);
    }

    #[test]
    fn unrelated_retirement_preserves_fbo_attachment_and_split_bindings() {
        let harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let gl = &harness.gl;
        let mut cache = EffectGlResourceCache::new();
        let key = |n| {
            EffectTextureKey::new(
                n,
                n,
                EffectTextureFormat::Rgba8,
                EffectTextureFilter::Nearest,
                EffectWorkingSpace::OutputEncodedSrgb,
            )
        };
        let old = cache.acquire(gl, key(8)).unwrap();
        cache.release(old.clone()).unwrap();
        cache.begin_scratch_activity_frame();
        let live = cache.acquire(gl, key(9)).unwrap();
        let lifecycle = cache.bind_lifecycle_composition_target(gl, &live).unwrap();
        let draw = cache.bind_draw_target(gl, &live).unwrap();
        let read = unsafe { gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING) };
        assert_eq!(read, Some(lifecycle));
        cache.cleanup_size_history(gl);
        assert!(!cache.gl_textures.contains_key(&old.id));
        assert_eq!(cache.scratch_fbo_attachment, Some(live.id));
        assert_eq!(cache.lifecycle_composition_fbo_attachment, Some(live.id));
        assert_eq!(
            unsafe { gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING) },
            Some(draw)
        );
        assert_eq!(
            unsafe { gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING) },
            read
        );
        assert_eq!(
            unsafe { gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) },
            glow::FRAMEBUFFER_COMPLETE
        );
        cache.release(live).unwrap();
        cache.cleanup_size_history(gl);
        assert_eq!(cache.scratch_fbo, Some(draw));
        assert_eq!(cache.lifecycle_composition_fbo, Some(lifecycle));
        assert_eq!(
            unsafe { gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING) },
            Some(draw)
        );
        assert_eq!(
            unsafe { gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING) },
            read
        );
        assert_eq!(
            unsafe { gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) },
            glow::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
        );
        assert_eq!(
            unsafe { gl.check_framebuffer_status(glow::READ_FRAMEBUFFER) },
            glow::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
        );
        cache.unbind_render_target(gl);
        cache.destroy(gl);
    }

    #[test]
    fn failed_checkout_drains_evicted_gl_backing() {
        let harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let gl = &harness.gl;
        let mut cache = EffectGlResourceCache::with_budget(512).unwrap();
        let key = |n| {
            EffectTextureKey::new(
                n,
                n,
                EffectTextureFormat::Rgba8,
                EffectTextureFilter::Nearest,
                EffectWorkingSpace::OutputEncodedSrgb,
            )
        };
        let old = cache.acquire(gl, key(8)).unwrap();
        let old_gl = cache.texture(&old).unwrap();
        cache.release(old.clone()).unwrap();
        assert!(cache.acquire(gl, key(16)).is_err());
        assert!(!cache.gl_textures.contains_key(&old.id));
        assert!(!unsafe { gl.is_texture(old_gl) });
        cache.destroy(gl);
    }

    #[test]
    fn cold_maintenance_keeps_active_gl_scratch_until_it_is_returned() {
        let harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let mut cache = EffectGlResourceCache::new();
        let key = EffectTextureKey::new(
            8,
            8,
            EffectTextureFormat::Rgba8,
            EffectTextureFilter::Nearest,
            EffectWorkingSpace::OutputEncodedSrgb,
        );
        let active = cache
            .acquire(&harness.gl, key)
            .expect("active scratch realizes");
        let texture = cache.gl_textures[&active.id];
        let warm_deadline = cache
            .next_scratch_maintenance_deadline()
            .expect("active scratch schedules warm maintenance");
        assert!(!cache.maintain_scratch(
            &harness.gl,
            warm_deadline + std::time::Duration::from_millis(1),
        ));
        let cold_deadline = cache
            .next_scratch_maintenance_deadline()
            .expect("active scratch still schedules cold convergence");
        let cold_now = cold_deadline + std::time::Duration::from_millis(1);

        assert!(!cache.maintain_scratch(&harness.gl, cold_now));
        assert!(cache.pool.is_checked_out(active.id));
        assert!(unsafe { harness.gl.is_texture(texture) });
        assert_eq!(cache.next_scratch_maintenance_deadline(), None);

        cache.release(active).expect("active scratch returns");
        let returned_deadline = cache
            .next_scratch_maintenance_deadline()
            .expect("returning active scratch re-arms cold cleanup");
        assert!(returned_deadline <= cold_now);
        assert!(!cache.maintain_scratch(&harness.gl, cold_now));
        assert!(!unsafe { harness.gl.is_texture(texture) });
        assert_eq!(cache.pool.metrics().reusable_scratch_count, 0);
        assert_eq!(cache.next_scratch_maintenance_deadline(), None);
        cache.destroy(&harness.gl);
    }

    #[test]
    fn synchronous_scene_renderer_warm_and_cold_maintenance_preserves_then_converges() {
        let mut harness = crate::egl_renderer::tests::GlesEffectTestHarness::new(16, 16);
        let make_key = |size| {
            EffectTextureKey::new(
                size,
                size,
                EffectTextureFormat::Rgba8,
                EffectTextureFilter::Nearest,
                EffectWorkingSpace::OutputEncodedSrgb,
            )
        };
        let stale = harness
            .renderer
            .effect_runtime
            .effect_resources
            .acquire(&harness.gl, make_key(8))
            .expect("stale renderer scratch allocates");
        let stale_id = stale.id;
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .release(stale)
            .expect("stale renderer scratch returns");
        let warm_deadline = harness
            .renderer
            .next_scratch_maintenance_deadline()
            .expect("synchronous renderer exposes its scratch deadline");

        harness
            .renderer
            .effect_runtime
            .effect_resources
            .begin_scratch_activity_frame();
        let previous = harness
            .renderer
            .effect_runtime
            .effect_resources
            .acquire(&harness.gl, make_key(9))
            .expect("previous epoch scratch allocates");
        let previous_id = previous.id;
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .release(previous)
            .expect("previous epoch scratch returns");
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .begin_scratch_activity_frame();
        let latest = harness
            .renderer
            .effect_runtime
            .effect_resources
            .acquire(&harness.gl, make_key(10))
            .expect("latest epoch scratch allocates");
        let latest_id = latest.id;
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .release(latest)
            .expect("latest epoch scratch returns");

        assert!(
            !harness
                .renderer
                .maintain_effect_scratch(warm_deadline + std::time::Duration::from_millis(1))
        );
        let warm_snapshot = harness.renderer.effect_scratch_residency_snapshot();
        assert_eq!(warm_snapshot.active_count, 0);
        assert_eq!(warm_snapshot.reusable_count, 2);
        assert_eq!(warm_snapshot.policy.warm_reclaimed_texture_count, 1);
        assert!(
            !harness
                .renderer
                .effect_runtime
                .effect_resources
                .gl_textures
                .contains_key(&stale_id)
        );
        assert!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .gl_textures
                .contains_key(&previous_id)
        );
        assert!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .gl_textures
                .contains_key(&latest_id)
        );

        let active = harness
            .renderer
            .effect_runtime
            .effect_resources
            .acquire(&harness.gl, make_key(10))
            .expect("protected latest scratch reuses");
        assert_eq!(active.id, latest_id);
        let cold_deadline = harness
            .renderer
            .next_scratch_maintenance_deadline()
            .expect("renderer keeps its cold deadline");
        assert!(
            !harness
                .renderer
                .maintain_effect_scratch(cold_deadline + std::time::Duration::from_millis(1))
        );
        let active_snapshot = harness.renderer.effect_scratch_residency_snapshot();
        assert_eq!(active_snapshot.active_count, 1);
        assert_eq!(active_snapshot.reusable_count, 0);
        assert!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .gl_textures
                .contains_key(&latest_id)
        );
        assert_eq!(harness.renderer.next_scratch_maintenance_deadline(), None);

        harness
            .renderer
            .effect_runtime
            .effect_resources
            .release(active)
            .expect("active scratch returns");
        let returned_deadline = harness
            .renderer
            .next_scratch_maintenance_deadline()
            .expect("renderer re-arms cleanup after the active lease returns");
        assert!(!harness.renderer.maintain_effect_scratch(returned_deadline));
        let cold_snapshot = harness.renderer.effect_scratch_residency_snapshot();
        assert_eq!(cold_snapshot.active_count, 0);
        assert_eq!(cold_snapshot.reusable_count, 0);
        assert_eq!(cold_snapshot.reusable_bytes, 0);
        assert_eq!(cold_snapshot.policy.pool_current_estimated_bytes, 0);
        assert_eq!(cold_snapshot.policy.cold_reclaim_events, 2);
        assert_eq!(cold_snapshot.policy.cold_reclaimed_texture_count, 2);
        assert_eq!(harness.renderer.next_scratch_maintenance_deadline(), None);
    }
}
