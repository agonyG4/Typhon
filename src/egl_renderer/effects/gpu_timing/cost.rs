//! Opt-in, observation-only GPU cost model. It consumes already available
//! asynchronous timestamps, never creates queries or waits for the GPU.
use oblivion_one::effects::{
    CompiledFrameGraph, CompiledRenderPass, EffectNodeKind, EffectRegion, GraphTexturePlan,
    GraphTextureSource, RenderPassKind, logical_rect_to_physical_coverage,
};
use rustc_hash::FxHashMap;

const MAX_BUCKETS: usize = 128;
const MAX_SCOPE_AGE: u64 = 120;
const MIN_SAMPLES: u32 = 4;
const MIN_SCOPES: u32 = 3;
const RATE_SCALE: u64 = 1 << 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct CostKey {
    shader: u8,
    flags: u16,
    sample_bytes_per_pixel: u16,
    write_bytes_per_pixel: u8,
    radius_band: u8,
    area_band: u8,
    rect_band: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CostWork {
    key: CostKey,
    pub(super) physical_pixels: u64,
    pub(super) sample_bytes: u64,
    pub(super) write_bytes: u64,
    units: u64,
}

impl CostWork {
    pub(crate) fn from_pass(
        graph: &CompiledFrameGraph,
        pass: &CompiledRenderPass,
        damage: &EffectRegion,
        canonical: bool,
    ) -> Option<Self> {
        Self::from_pass_with_storage(graph, pass, damage, canonical, |texture| {
            Some(match texture.source {
                GraphTextureSource::Intermediate | GraphTextureSource::PrecomputedBackdrop => 8,
                _ => 4,
            })
        })
    }

    /// Use the actual realized storage class, not the logical texture role.
    /// Missing physical evidence excludes a sample rather than guessing.
    pub(crate) fn from_pass_with_storage(
        graph: &CompiledFrameGraph,
        pass: &CompiledRenderPass,
        damage: &EffectRegion,
        canonical: bool,
        mut bytes_per_pixel: impl FnMut(&GraphTexturePlan) -> Option<u8>,
    ) -> Option<Self> {
        if damage.is_empty() {
            return None;
        }
        let output = super::super::resources::find_graph_texture(graph, pass.output?)?;
        let (shader, taps) = match pass.kind {
            RenderPassKind::NormalizeInput => (0, 1),
            RenderPassKind::DualKawaseDownsample => (1, 5),
            RenderPassKind::DualKawaseUpsample if pass.final_kawase_upsample => (2, 8),
            RenderPassKind::DualKawaseUpsample => (3, 8),
            RenderPassKind::GaussianDownsample => (10, 1),
            RenderPassKind::GaussianHorizontal | RenderPassKind::GaussianVertical => {
                // Centre plus one bilinear pair per two texels of support on each side.
                let support = oblivion_one::effects::gaussian_kernel_support_texels(
                    pass.blur_radius.unwrap_or(1.0),
                );
                (
                    11,
                    u16::try_from(1 + 2 * support.div_ceil(2)).unwrap_or(u16::MAX),
                )
            }
            RenderPassKind::Fragment => (4, 1),
            RenderPassKind::Blend => (5, 1),
            RenderPassKind::Mask => (6, 1),
            RenderPassKind::Composite if pass.terminal_kawase.is_some() => (7, 8),
            RenderPassKind::Composite => (8, 1),
            RenderPassKind::OutputPostProcess => (9, 1),
            // Replay depends on scene command complexity, not just pixel area.
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture => return None,
        };
        let mut flags = u16::from(canonical)
            | ((pass.color_conversion as u16) << 1)
            | (u16::from(pass.encode_output) << 3)
            | ((pass.alpha_mode as u16) << 4);
        if let Some(coverage) = &pass.coverage {
            flags |= u16::from(coverage.rounded_rect.is_some()) << 6;
            flags |= u16::from(coverage.triangle.is_some()) << 7;
        }
        let mut stages = |stage: &EffectNodeKind| -> Option<()> {
            flags |= match stage {
                EffectNodeKind::ColorMatrix(_) => 1 << 8,
                EffectNodeKind::Tint(_) => 1 << 9,
                EffectNodeKind::Noise(_) => 1 << 10,
                EffectNodeKind::Blend(spec) => (spec.mode as u16) << 12,
                EffectNodeKind::Mask(spec) => (spec.mode as u16) << 12,
                // No trustworthy static instruction count for custom shaders.
                _ => return None,
            };
            Some(())
        };
        for stage in pass.stage.iter().chain(&pass.fused_stages) {
            stages(stage)?;
        }
        if let Some(terminal) = &pass.terminal_kawase {
            stages(&terminal.local_stage)?;
            for stage in &terminal.fused_local_stages {
                stages(stage)?;
            }
        }
        if pass.inputs.is_empty() {
            return None;
        }
        let mut input_bytes = 0u16;
        for &id in &pass.inputs {
            let input = super::super::resources::find_graph_texture(graph, id)?;
            input_bytes = input_bytes.checked_add(u16::from(bytes_per_pixel(input)?))?;
            // Downsample decoding cost and texture format are distinct.
            if input.working_space == oblivion_one::effects::EffectWorkingSpace::OutputEncodedSrgb {
                flags |= 1 << 11;
            }
        }
        let sample_bpp = input_bytes.checked_mul(taps)?;
        let write_bpp = bytes_per_pixel(output)?;
        let (pixels, rects) = if damage.bounding_rect().is_none() {
            (
                u64::from(output.width).checked_mul(u64::from(output.height))?,
                1,
            )
        } else {
            let mut pixels = 0u64;
            let mut rects = 0usize;
            for rect in damage.rects() {
                if let Some(coverage) = logical_rect_to_physical_coverage(*rect, output) {
                    pixels = pixels
                        .checked_add(u64::from(coverage.width()) * u64::from(coverage.height()))?;
                    rects += 1;
                }
            }
            (pixels, rects)
        };
        if pixels == 0 || rects == 0 {
            return None;
        }
        let radius = pass
            .terminal_kawase
            .as_ref()
            .map(|tail| tail.blur_radius)
            .or(pass.blur_radius)
            .unwrap_or(0.0);
        if !radius.is_finite() || radius < 0.0 {
            return None;
        }
        let radius_band = if radius == 0.0 {
            0
        } else if radius <= 2.0 {
            1
        } else if radius <= 8.0 {
            2
        } else {
            3
        };
        let key = CostKey {
            shader,
            flags,
            sample_bytes_per_pixel: sample_bpp,
            write_bytes_per_pixel: write_bpp,
            radius_band,
            area_band: (pixels.ilog2() / 2) as u8,
            rect_band: (rects.ilog2().min(7)) as u8,
        };
        // Fixed per-rectangle weight is a heuristic, not measured hardware
        // throughput. Area buckets avoid extrapolating tiny draws to fullscreen.
        let units = pixels.checked_add((rects as u64).checked_mul(256)?)?;
        Some(Self {
            key,
            physical_pixels: pixels,
            units,
            sample_bytes: pixels.checked_mul(u64::from(sample_bpp))?,
            write_bytes: pixels.checked_mul(u64::from(write_bpp))?,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct Rate {
    ns_per_unit_q16: u64,
    samples: u32,
    scopes: u32,
    last_scope: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CostSample {
    pub(super) work: CostWork,
    pub(super) predicted_ns: Option<u64>,
    pub(super) observed_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct CostReport {
    pub(super) eligible_passes: usize,
    pub(super) invalid_samples: usize,
    pub(super) predicted_passes: usize,
    pub(super) observed_ns: u64,
    pub(super) matched_observed_ns: u64,
    pub(super) predicted_ns: u64,
    pub(super) absolute_error_ns: u64,
    pub(super) physical_pixels: u64,
    pub(super) sample_bytes: u64,
    pub(super) write_bytes: u64,
    pub(super) trained_buckets: usize,
}

#[derive(Debug, Default)]
pub(super) struct GpuCostModel {
    rates: FxHashMap<CostKey, Rate>,
}

impl GpuCostModel {
    pub(super) fn estimate(&self, work: CostWork, scope: u64) -> Option<u64> {
        let rate = self.rates.get(&work.key)?;
        if rate.samples < MIN_SAMPLES
            || rate.scopes < MIN_SCOPES
            || scope <= rate.last_scope
            || scope - rate.last_scope > MAX_SCOPE_AGE
        {
            return None;
        }
        u64::try_from(
            u128::from(rate.ns_per_unit_q16) * u128::from(work.units) / u128::from(RATE_SCALE),
        )
        .ok()
        .filter(|ns| *ns > 0)
    }

    fn observe(&mut self, work: CostWork, observed_ns: u64, scope: u64) {
        if observed_ns == 0 || observed_ns > 1_000_000_000 {
            return;
        }
        let Ok(rate) = u64::try_from(
            u128::from(observed_ns) * u128::from(RATE_SCALE) / u128::from(work.units),
        ) else {
            return;
        };
        if rate == 0 {
            return;
        }
        if !self.rates.contains_key(&work.key) && self.rates.len() >= MAX_BUCKETS {
            if let Some(key) = self
                .rates
                .iter()
                .min_by_key(|(_, rate)| rate.last_scope)
                .map(|(key, _)| *key)
            {
                self.rates.remove(&key);
            }
        }
        let entry = self.rates.entry(work.key).or_insert(Rate {
            ns_per_unit_q16: rate,
            samples: 0,
            scopes: 0,
            last_scope: 0,
        });
        if scope < entry.last_scope {
            return;
        }
        if scope.saturating_sub(entry.last_scope) > MAX_SCOPE_AGE {
            *entry = Rate {
                ns_per_unit_q16: rate,
                samples: 0,
                scopes: 0,
                last_scope: 0,
            };
        }
        entry.ns_per_unit_q16 =
            ((u128::from(entry.ns_per_unit_q16) * 7 + u128::from(rate)) / 8) as u64;
        entry.samples = entry.samples.saturating_add(1);
        if entry.last_scope != scope {
            entry.scopes = entry.scopes.saturating_add(1);
            entry.last_scope = scope;
        }
    }

    pub(super) fn complete_scope(&mut self, scope: u64, samples: &[CostSample]) -> CostReport {
        let mut report = CostReport::default();
        for sample in samples {
            if sample.observed_ns == 0 || sample.observed_ns > 1_000_000_000 {
                report.invalid_samples += 1;
                continue;
            }
            report.eligible_passes += 1;
            report.observed_ns = report.observed_ns.saturating_add(sample.observed_ns);
            report.physical_pixels = report
                .physical_pixels
                .saturating_add(sample.work.physical_pixels);
            report.sample_bytes = report.sample_bytes.saturating_add(sample.work.sample_bytes);
            report.write_bytes = report.write_bytes.saturating_add(sample.work.write_bytes);
            if let Some(predicted) = sample.predicted_ns {
                report.predicted_passes += 1;
                report.predicted_ns = report.predicted_ns.saturating_add(predicted);
                report.matched_observed_ns = report
                    .matched_observed_ns
                    .saturating_add(sample.observed_ns);
                report.absolute_error_ns = report
                    .absolute_error_ns
                    .saturating_add(predicted.abs_diff(sample.observed_ns));
            }
            self.observe(sample.work, sample.observed_ns, scope);
        }
        report.trained_buckets = self.rates.len();
        report
    }

    pub(super) fn reset(&mut self) {
        self.rates.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::effects::*;

    fn work(pixels: u64, rects: u64, shader: u8) -> CostWork {
        CostWork {
            key: CostKey {
                shader,
                flags: 0,
                sample_bytes_per_pixel: 40,
                write_bytes_per_pixel: 8,
                radius_band: 1,
                area_band: (pixels.ilog2() / 2) as u8,
                rect_band: rects.ilog2() as u8,
            },
            physical_pixels: pixels,
            sample_bytes: pixels * 40,
            write_bytes: pixels * 8,
            units: pixels + rects * 256,
        }
    }

    #[test]
    fn gpu_cost_model_requires_independent_recent_scopes_and_matching_features() {
        let mut model = GpuCostModel::default();
        let w = work(4096, 1, 1);
        let observed = w.units * 3;
        for _ in 0..16 {
            model.observe(w, observed, 1);
        }
        assert_eq!(model.estimate(w, 2), None);
        model.observe(w, observed, 2);
        assert_eq!(model.estimate(w, 3), None);
        model.observe(w, observed, 3);
        assert_eq!(model.estimate(w, 4), Some(observed));
        assert_eq!(model.estimate(work(8192, 1, 1), 4), Some((8192 + 256) * 3));
        for changed in [work(4096, 1, 2), work(4096, 2, 1), work(100_000, 1, 1)] {
            assert_eq!(model.estimate(changed, 4), None);
        }
        assert_eq!(model.estimate(w, 124), None);
        model.observe(w, observed, 124);
        assert_eq!(model.estimate(w, 125), None);
    }

    #[test]
    fn gpu_cost_model_bounded_history_and_invalid_samples() {
        let mut model = GpuCostModel::default();
        let first = work(4096, 1, 1);
        for scope in 1..=4 {
            model.observe(first, first.units * 2, scope);
        }
        assert!(model.estimate(first, 5).is_some());
        model.observe(first, 0, 5);
        model.observe(first, 1_000_000_001, 5);
        assert_eq!(model.estimate(first, 5), Some(first.units * 2));
        for i in 0..MAX_BUCKETS + 10 {
            let mut w = first;
            w.key.flags = (i + 1) as u16;
            model.observe(w, w.units, i as u64 + 6);
        }
        assert_eq!(model.rates.len(), MAX_BUCKETS);
        assert!(!model.rates.contains_key(&first.key));
        model.reset();
        assert!(model.rates.is_empty());
    }

    #[test]
    fn gpu_cost_report_excludes_invalid_measurements() {
        let mut model = GpuCostModel::default();
        let w = work(4096, 1, 1);
        let samples = [0, 1_000_000_001].map(|observed_ns| CostSample {
            work: w,
            predicted_ns: Some(1234),
            observed_ns,
        });
        let report = model.complete_scope(1, &samples);
        assert_eq!(report.invalid_samples, 2);
        assert_eq!(report.eligible_passes, 0);
        assert_eq!(report.predicted_passes, 0);
        assert_eq!(report.absolute_error_ns, 0);
        assert!(model.rates.is_empty());
    }

    #[test]
    fn gpu_cost_model_compares_prediction_before_training() {
        let mut model = GpuCostModel::default();
        let w = work(4096, 1, 1);
        for scope in 1..=4 {
            model.observe(w, w.units * 2, scope);
        }
        let predicted = model.estimate(w, 5).unwrap();
        let report = model.complete_scope(
            5,
            &[
                CostSample {
                    work: w,
                    predicted_ns: Some(predicted),
                    observed_ns: w.units * 4,
                },
                CostSample {
                    work: work(4096, 1, 2),
                    predicted_ns: None,
                    observed_ns: 500,
                },
            ],
        );
        assert_eq!(report.predicted_passes, 1);
        assert_eq!(report.eligible_passes, 2);
        assert_eq!(report.predicted_ns, predicted);
        assert_eq!(report.matched_observed_ns, w.units * 4);
        assert_eq!(report.absolute_error_ns, w.units * 2);
        assert_eq!(report.observed_ns, w.units * 4 + 500);
        assert!(model.estimate(w, 6).unwrap() > predicted);
    }

    fn fixture() -> CompiledFrameGraph {
        let bounds = EffectRect::new(10, 20, 101, 81).unwrap();
        let make_texture = |id, width, height, source, working_space| GraphTexturePlan {
            id: GraphTextureId::new(id).unwrap(),
            source,
            width,
            height,
            domain: bounds,
            working_space,
            origin: GraphTextureOrigin::BottomLeft,
            first_use: None,
            last_use: None,
        };
        let textures = vec![
            make_texture(
                1,
                101,
                81,
                GraphTextureSource::CapturedScene,
                EffectWorkingSpace::OutputEncodedSrgb,
            ),
            make_texture(
                2,
                51,
                41,
                GraphTextureSource::Intermediate,
                EffectWorkingSpace::LinearSrgb,
            ),
        ];
        let pass = CompiledRenderPass {
            id: GraphPassId::new(1).unwrap(),
            kind: RenderPassKind::DualKawaseDownsample,
            final_kawase_upsample: false,
            inputs: vec![textures[0].id],
            output: Some(textures[1].id),
            damage: EffectRegion::from_rect(bounds),
            instance: EffectInstanceId::new(1).unwrap(),
            anchor: oblivion_one::compositor::EffectAnchor::OutputPostProcess,
            blur_radius: Some(2.0),
            stage: None,
            fused_stages: Vec::new(),
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            alpha_mode: EffectAlphaMode::Preserve,
            encode_output: false,
            color_conversion: EffectColorConversion::DecodeSrgbToLinear,
            checkpoint_dependencies: Vec::new(),
            visual_group: None,
            anchor_scope: oblivion_one::compositor::EffectAnchorScope::VisualGroup,
            composite_opacity: None,
            visible_clip_fallback: None,
            terminal_kawase: None,
        };
        CompiledFrameGraph {
            passes: vec![pass],
            textures,
            instances: Vec::new(),
            final_damage: EffectRegion::empty(),
            stats: Default::default(),
        }
    }

    #[test]
    fn gpu_cost_features_use_physical_texels_and_nominal_sampling_bytes() {
        let mut graph = fixture();
        let p = &graph.passes[0];
        let w = CostWork::from_pass(&graph, p, &p.damage, true).unwrap();
        assert_eq!(w.physical_pixels, 51 * 41);
        assert_eq!(w.sample_bytes, 51 * 41 * 5 * 4);
        assert_eq!(w.write_bytes, 51 * 41 * 8);
        let partial = EffectRegion::from_rect(EffectRect::new(10, 20, 2, 2).unwrap());
        let w = CostWork::from_pass(&graph, p, &partial, true).unwrap();
        assert_eq!(w.physical_pixels, 4);
        assert!(CostWork::from_pass(&graph, p, &EffectRegion::empty(), true).is_none());
        graph.passes[0].kind = RenderPassKind::SceneCapture;
        assert!(
            CostWork::from_pass(&graph, &graph.passes[0], &graph.passes[0].damage, true).is_none()
        );
        graph.passes[0].kind = RenderPassKind::Fragment;
        graph.passes[0].stage = Some(EffectNodeKind::CustomFragment(CustomFragmentSpec {
            shader: ShaderModuleId::new(11).unwrap(),
            declared_footprint: EffectFootprint::symmetric(1),
            uniforms: Vec::new(),
            auxiliary_inputs: Vec::new(),
        }));
        assert!(
            CostWork::from_pass(&graph, &graph.passes[0], &graph.passes[0].damage, true).is_none()
        );
    }

    #[test]
    fn physical_gpu_cost_storage_separates_compact_and_ordinary_buckets() {
        let graph = fixture();
        let pass = &graph.passes[0];
        let regular = CostWork::from_pass(&graph, pass, &pass.damage, true).unwrap();
        let compact = CostWork::from_pass_with_storage(&graph, pass, &pass.damage, true, |t| {
            Some(if t.source == GraphTextureSource::Intermediate {
                2
            } else {
                4
            })
        })
        .unwrap();
        assert_eq!(compact.physical_pixels, regular.physical_pixels);
        assert_eq!(compact.sample_bytes, regular.sample_bytes);
        assert_eq!(compact.write_bytes * 4, regular.write_bytes);
        assert_ne!(regular.key, compact.key);
        let mut model = GpuCostModel::default();
        for scope in 1..=4 {
            model.observe(regular, 4000, scope);
        }
        assert!(model.estimate(regular, 5).is_some());
        assert_eq!(model.estimate(compact, 5), None);
        assert!(
            CostWork::from_pass_with_storage(&graph, pass, &pass.damage, true, |_| None).is_none()
        );
    }

    #[test]
    fn gpu_cost_model_replays_synthetic_timestamps_without_prediction_leakage() {
        use super::super::*;
        fn scope(
            state: &mut TimingState,
            w: CostWork,
            invalid: bool,
            dropped: bool,
        ) -> GpuTimingRecord {
            let scope = state.begin_scope(Some(1)).unwrap();
            let metadata = TimingSpanMetadata {
                scope_id: scope.scope_id,
                frame_id: Some(1),
                pass_id: Some(1),
                instance_id: Some(1),
                purpose: TimingSpanPurpose::Pass,
                kind: Some(RenderPassKind::DualKawaseDownsample),
                work: PassTimingWork {
                    cost: Some(w),
                    ..Default::default()
                },
                capture: None,
                replay_execution: None,
                host_timing: None,
                scene_replay: None,
                scene_replay_execution: None,
                checkpoint_command: None,
            };
            let token = state.begin_pass(scope, metadata).unwrap();
            assert!(state.finish(token));
            let duration = w.units * 3;
            assert!(matches!(
                state.poll_front(true, Some((10, 10 + duration))),
                PollOutcome::Ready { .. }
            ));
            if invalid {
                state.invalidate_cost_scope(scope.scope_id);
            }
            if dropped {
                state.aggregates[0].dropped_passes += 1;
            }
            assert!(state.finish(scope.total));
            match state.poll_front(true, Some((0, 20 + duration))) {
                PollOutcome::Ready {
                    record: Some(record),
                    ..
                } => record,
                other => panic!("unexpected {other:?}"),
            }
        }
        let mut state = TimingState::active_for_test(8).with_cost_model(true);
        let w = work(4096, 1, 1);
        for _ in 0..4 {
            assert_eq!(
                scope(&mut state, w, false, false)
                    .cost_report
                    .unwrap()
                    .predicted_passes,
                0
            );
        }
        let report = scope(&mut state, w, false, false).cost_report.unwrap();
        assert_eq!(report.predicted_passes, 1);
        assert_eq!(report.predicted_ns, w.units * 3);
        assert_eq!(report.absolute_error_ns, 0);
        assert!(scope(&mut state, w, true, false).cost_report.is_none());
        assert!(scope(&mut state, w, false, true).cost_report.is_none());
        state.invalidate_pending_for_test();
        assert_eq!(
            scope(&mut state, w, false, false)
                .cost_report
                .unwrap()
                .predicted_passes,
            0
        );
        let mut disabled = TimingState::active_for_test(8);
        assert!(scope(&mut disabled, w, false, false).cost_report.is_none());
    }

    #[test]
    #[ignore = "manual CPU GPU-cost bookkeeping benchmark (synthetic timings)"]
    fn benchmark_gpu_cost_model_bookkeeping() {
        use std::{hint::black_box, time::Instant};
        for passes in [8, 32, 128, 512] {
            let workloads: Vec<_> = (0..passes)
                .map(|i| work(4096 + (i % 5) as u64 * 512, 1, (i % 8) as u8))
                .collect();
            let mut model = GpuCostModel::default();
            let mut samples = Vec::with_capacity(passes);
            let mut elapsed = Vec::new();
            let mut scope = 1u64;
            for _ in 0..5 {
                let start = Instant::now();
                for _ in 0..1000 {
                    samples.clear();
                    for &w in &workloads {
                        samples.push(CostSample {
                            work: w,
                            predicted_ns: model.estimate(w, scope),
                            observed_ns: w.units * 3,
                        });
                    }
                    black_box(model.complete_scope(scope, &samples));
                    scope += 1;
                }
                elapsed.push(start.elapsed().as_nanos() as f64 / 1000.0);
            }
            elapsed.sort_by(f64::total_cmp);
            println!(
                "{passes} passes: estimate + train {:.2} us/scope; {:.1} ns/pass",
                elapsed[2] / 1000.,
                elapsed[2] / passes as f64
            );
        }
    }
}
