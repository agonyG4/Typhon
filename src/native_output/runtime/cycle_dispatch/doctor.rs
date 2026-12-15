use super::*;

pub(super) fn cursor_configuration_doctor_severity(
    runtime_available: bool,
    active_theme_available: bool,
    software_fallback_available: bool,
    active_matches_desired: bool,
    persistence: oblivion_one::control_snapshots::CursorPersistenceSnapshot,
    asset_source: oblivion_one::control_snapshots::CursorAssetSource,
) -> DoctorSeverity {
    use oblivion_one::control_snapshots::{CursorAssetSource, CursorPersistenceSnapshot};

    if !runtime_available || (!active_theme_available && !software_fallback_available) {
        return DoctorSeverity::Error;
    }
    if !active_matches_desired {
        return DoctorSeverity::Warning;
    }
    if matches!(asset_source, CursorAssetSource::BuiltinFallback) {
        return DoctorSeverity::Warning;
    }
    match persistence {
        CursorPersistenceSnapshot::Invalid
        | CursorPersistenceSnapshot::Insecure
        | CursorPersistenceSnapshot::WriteFailed => DoctorSeverity::Warning,
        CursorPersistenceSnapshot::Saved | CursorPersistenceSnapshot::Missing => DoctorSeverity::Ok,
    }
}

pub(super) fn doctor_check(
    id: &str,
    severity: DoctorSeverity,
    summary: impl Into<String>,
) -> DoctorCheck {
    DoctorCheck {
        id: id.to_string(),
        severity,
        summary: summary.into(),
        detail: None,
    }
}

pub(super) fn doctor_check_with_detail(
    id: &str,
    severity: DoctorSeverity,
    summary: impl Into<String>,
    detail: impl Into<String>,
) -> DoctorCheck {
    DoctorCheck {
        id: id.to_string(),
        severity,
        summary: summary.into(),
        detail: Some(detail.into()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectScanoutDoctorFormat {
    pub(super) fourcc: u32,
    pub(super) name: &'static str,
    pub(super) modifier: Option<u64>,
    pub(super) proven_opaque: bool,
    pub(super) primary_plane_supported: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectScanoutDoctorScene {
    pub(super) scene_candidate: bool,
    pub(super) scene_root: Option<u32>,
    pub(super) scanout_source: Option<u32>,
    pub(super) group_surfaces: Vec<String>,
    pub(super) group_surfaces_truncated: bool,
    pub(super) visible_above: Vec<String>,
    pub(super) visible_above_truncated: bool,
    pub(super) scanout_format: Option<DirectScanoutDoctorFormat>,
    pub(super) opacity: &'static str,
    pub(super) scene_blockers: Vec<&'static str>,
    pub(super) effects_visible_instance_count: u32,
    pub(super) effects_presentation_instance_count: u32,
    pub(super) effects_culled_instance_count: u32,
    pub(super) effects_outside_output_instance_count: u32,
    pub(super) effects_occluded_instance_count: u32,
    pub(super) effects_contributing_instance_count: u32,
    pub(super) effect_requires_composition: bool,
    pub(super) effects: Vec<String>,
    pub(super) effects_truncated: bool,
    pub(super) semantic_solitary_fullscreen: bool,
}

impl DirectScanoutDoctorScene {
    pub(super) fn from_analysis(
        analysis: &DirectScanoutSceneAnalysis,
        semantic_solitary_fullscreen: bool,
        scanout_capabilities: Option<&DirectScanoutFeedbackCapabilities>,
        (visible_above, visible_above_truncated): (Vec<String>, bool),
        effects: &DirectScanoutEffectDoctorDetails,
    ) -> Self {
        const MAX_GROUP_SURFACES: usize = 32;
        let group = analysis.coverage.covering_application_group.as_ref();
        let scene_root = group.map(|group| group.root_surface_id);
        let scanout_source = group.and_then(|group| {
            group
                .covering_surface
                .as_ref()
                .map(|surface| surface.surface_id)
        });
        let source_order = group.and_then(|group| {
            let source_id = scanout_source?;
            group
                .surface_details
                .iter()
                .position(|surface| surface.surface_id == source_id)
        });
        let group_surfaces = group
            .map(|group| {
                group
                    .surface_details
                    .iter()
                    .take(MAX_GROUP_SURFACES)
                    .enumerate()
                    .map(|(order, surface)| {
                        let relation = match source_order {
                            Some(source_order) if order < source_order => "below_source",
                            Some(source_order) if order == source_order => "source",
                            Some(_) => "above_source",
                            None => "unselected",
                        };
                        format!(
                            "{{id:{} order:{} backend:{} buffer_source:{} format:{} target:{},{},{},{} relation:{}}}",
                            surface.surface_id,
                            order,
                            direct_scanout_doctor_backend(surface.backend),
                            direct_scanout_doctor_buffer_source(surface.buffer_source),
                            direct_scanout_doctor_format(surface.format),
                            surface.target.x(),
                            surface.target.y(),
                            surface.target.width(),
                            surface.target.height(),
                            relation,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let group_surfaces_truncated =
            group.is_some_and(|group| group.surface_details.len() > MAX_GROUP_SURFACES);
        let scanout_format = group
            .and_then(|group| group.covering_surface.as_ref())
            .and_then(|surface| {
                let format = surface.format?;
                let primary_plane_supported = surface.modifier.and_then(|modifier| {
                    scanout_capabilities
                        .map(|capabilities| capabilities.supports(format.as_fourcc(), modifier.0))
                });
                Some(DirectScanoutDoctorFormat {
                    fourcc: format.as_fourcc(),
                    name: direct_scanout_doctor_format_name(format),
                    modifier: surface.modifier.map(|modifier| modifier.0),
                    proven_opaque: analysis.coverage.opacity.is_proven_opaque(),
                    primary_plane_supported,
                })
            });
        Self {
            scene_candidate: analysis.candidate.is_some(),
            scene_root,
            scanout_source,
            group_surfaces,
            group_surfaces_truncated,
            visible_above,
            visible_above_truncated,
            scanout_format,
            opacity: analysis.coverage.opacity.as_str(),
            scene_blockers: analysis
                .blockers
                .reasons()
                .iter()
                .map(|reason| reason.as_str())
                .collect(),
            effects_visible_instance_count: effects.raw_instance_count,
            effects_presentation_instance_count: effects.presentation_instance_count,
            effects_culled_instance_count: effects.culled_instance_count,
            effects_outside_output_instance_count: effects.outside_output_instance_count,
            effects_occluded_instance_count: effects.occluded_instance_count,
            effects_contributing_instance_count: effects.contributing_instance_count,
            effect_requires_composition: effects.requires_composition,
            effects: effects.details.clone(),
            effects_truncated: effects.details_truncated,
            semantic_solitary_fullscreen,
        }
    }
}

fn direct_scanout_doctor_backend(backend: SurfaceRenderBackend) -> &'static str {
    match backend {
        SurfaceRenderBackend::NativeWayland => "wayland",
        SurfaceRenderBackend::Xwayland => "xwayland",
    }
}

fn direct_scanout_doctor_buffer_source(source: SurfaceBufferSource) -> &'static str {
    match source {
        SurfaceBufferSource::Shm => "shm",
        SurfaceBufferSource::Dmabuf => "dmabuf",
    }
}

fn direct_scanout_doctor_format(
    format: Option<oblivion_one::render_backend::buffer::DrmFormat>,
) -> String {
    format.map_or_else(
        || "unknown".to_string(),
        |format| format!("0x{:08x}", format.as_fourcc()),
    )
}

fn direct_scanout_doctor_format_name(format: DrmFormat) -> &'static str {
    match format {
        DrmFormat::Argb8888 => "ARGB8888",
        DrmFormat::Xrgb8888 => "XRGB8888",
        DrmFormat::Xbgr8888 => "XBGR8888",
        DrmFormat::Other(v) if v == u32::from_le_bytes(*b"XR30") => "XRGB2101010",
        DrmFormat::Other(v) if v == u32::from_le_bytes(*b"XB30") => "XBGR2101010",
        DrmFormat::Other(_) => "OTHER",
    }
}

fn direct_scanout_doctor_scanout_format(format: Option<&DirectScanoutDoctorFormat>) -> String {
    format.map_or_else(
        || "none".to_string(),
        |format| {
            format!(
                "{{fourcc:0x{:08x} name:{} modifier:{} proven_opaque:{} primary_plane_supported:{}}}",
                format.fourcc,
                format.name,
                format
                    .modifier
                    .map_or_else(|| "unknown".to_string(), |modifier| format!("0x{modifier:x}")),
                format.proven_opaque,
                format
                    .primary_plane_supported
                    .map_or_else(|| "unknown".to_string(), |supported| supported.to_string()),
            )
        },
    )
}

const MAX_DOCTOR_MODIFIERS: usize = 16;

pub(super) fn format_dmabuf_feedback_source_format(
    fourcc: Option<u32>,
    modifiers: Option<&[u64]>,
) -> String {
    let Some(fourcc) = fourcc else {
        return "none".to_string();
    };
    let name = direct_scanout_doctor_format_name(DrmFormat::from_fourcc(fourcc));
    let Some(modifiers) = modifiers else {
        return format!("{{fourcc:0x{fourcc:08x} name:{name} modifiers:unavailable}}");
    };
    let displayed = modifiers
        .iter()
        .take(MAX_DOCTOR_MODIFIERS)
        .map(|modifier| format!("0x{modifier:016x}"))
        .collect::<Vec<_>>();
    format!(
        "{{fourcc:0x{fourcc:08x} name:{name} modifiers:[{}] modifiers_truncated:{}}}",
        displayed.join(","),
        modifiers.len() > MAX_DOCTOR_MODIFIERS,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DirectScanoutDoctorRuntime {
    pub(super) direct_pending: bool,
    pub(super) direct_inhibited: bool,
    pub(super) worker_transport: &'static str,
    pub(super) worker_running: bool,
    pub(super) atomic_commit_pending: bool,
    pub(super) ready_frame_queued: bool,
    pub(super) output_render_in_progress: bool,
    pub(super) pending_interactive_visual_work: bool,
    pub(super) session_active: bool,
}

pub(super) fn format_direct_scanout_doctor_detail(
    scene: &DirectScanoutDoctorScene,
    feature_state: FeatureState,
    runtime: DirectScanoutDoctorRuntime,
    counters: Option<&DirectScanoutCounters>,
) -> String {
    let scene_root = scene
        .scene_root
        .map_or_else(|| "none".to_string(), |root| root.to_string());
    let scanout_source = scene
        .scanout_source
        .map_or_else(|| "none".to_string(), |surface| surface.to_string());
    let scene_blockers = if scene.scene_blockers.is_empty() {
        "none".to_string()
    } else {
        scene.scene_blockers.join(",")
    };
    format!(
        "scene_candidate={} scene_root={} scanout_source={} scanout_format={} group_surfaces=[{}] group_surfaces_truncated={} visible_above=[{}] visible_above_truncated={} opacity={} effects_visible_instance_count={} effects_presentation_instance_count={} effects_culled_instance_count={} effects_outside_output_instance_count={} effects_occluded_instance_count={} effects_contributing_instance_count={} effect_requires_composition={} effects=[{}] effects_truncated={} scene_blockers={} semantic_solitary_fullscreen={} feature_state={} runtime={{direct_pending:{} direct_inhibited:{} worker_transport:{} worker_running:{} atomic_commit_pending:{} ready_frame_queued:{} output_render_in_progress:{} pending_interactive_visual_work:{} session_active:{}}} counters={}",
        scene.scene_candidate,
        scene_root,
        scanout_source,
        direct_scanout_doctor_scanout_format(scene.scanout_format.as_ref()),
        scene.group_surfaces.join(","),
        scene.group_surfaces_truncated,
        scene.visible_above.join(","),
        scene.visible_above_truncated,
        scene.opacity,
        scene.effects_visible_instance_count,
        scene.effects_presentation_instance_count,
        scene.effects_culled_instance_count,
        scene.effects_outside_output_instance_count,
        scene.effects_occluded_instance_count,
        scene.effects_contributing_instance_count,
        scene.effect_requires_composition,
        scene.effects.join(","),
        scene.effects_truncated,
        scene_blockers,
        scene.semantic_solitary_fullscreen,
        feature_state.as_str(),
        runtime.direct_pending,
        runtime.direct_inhibited,
        runtime.worker_transport,
        runtime.worker_running,
        runtime.atomic_commit_pending,
        runtime.ready_frame_queued,
        runtime.output_render_in_progress,
        runtime.pending_interactive_visual_work,
        runtime.session_active,
        format_direct_scanout_counters(counters),
    )
}

fn format_direct_scanout_counters(counters: Option<&DirectScanoutCounters>) -> String {
    let Some(counters) = counters else {
        return "unavailable".to_string();
    };
    format!(
        "{{candidate_checks:{} candidates_accepted:{} import_attempts:{} import_cache_hits:{} import_successes_uncached:{} import_failures:{} validation_cache_hits:{} validation_cache_misses:{} validation_key_misses:{} validation_overlay_bypasses:{} validation_in_fence_bypasses:{} test_only_total_ns:{} test_only_max_ns:{} validation_rejection_cooldown_hits:{} pending_prepare_imports:{} pending_prepare_reuses:{} pending_prepare_failures:{} test_only_attempts:{} test_only_rejections:{} real_submit_attempts:{} submit_rejections:{} submissions:{} presentations:{} entries:{} exits:{} first_blocker:{} last_blocker:{} blocker_set:{}}}",
        counters.candidate_checks,
        counters.candidates_accepted,
        counters.import_attempts,
        counters.import_cache_hits,
        counters.import_attempts
            .saturating_sub(counters.import_cache_hits)
            .saturating_sub(counters.import_failures),
        counters.import_failures,
        counters.validation_cache_hits,
        counters.validation_cache_misses,
        counters
            .validation_cache_misses
            .saturating_sub(counters.validation_overlay_bypasses)
            .saturating_sub(counters.validation_in_fence_bypasses),
        counters.validation_overlay_bypasses,
        counters.validation_in_fence_bypasses,
        counters.test_only_timing.total_ns,
        counters.test_only_timing.max_ns,
        counters.validation_rejection_cooldown_hits,
        counters.pending_prepare_imports,
        counters.pending_prepare_reuses,
        counters.pending_prepare_failures,
        counters.test_only_attempts,
        counters.test_only_rejections,
        counters.real_submit_attempts,
        counters.submit_rejections,
        counters.submissions,
        counters.presentations,
        counters.entries,
        counters.exits,
        counters.first_blocker.unwrap_or("none"),
        counters.last_blocker.unwrap_or("none"),
        counters.blocker_set,
    )
}
