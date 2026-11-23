use super::popup::XdgWindowGeometry;
use super::{RenderableSurface, SurfaceData, SurfaceOpaqueRegion, WindowBackend};
use crate::blur_policy::{
    BlurApplicationMode, BlurAssignment, BlurAssignmentCounts, BlurBackend, BlurLayerMode,
    BlurPolicyConfig, BlurPolicySnapshot, BlurRuleAction, BlurTargetKind, BlurWindowTarget,
    BlurXwaylandMode, CompiledBlurRules, SurfaceAlphaCapability,
};
use crate::compositor::effects::EffectAnchorScope;
use crate::effects::{EffectRect, EffectRegion};
use std::path::Path;
use wayland_server::Resource;

const MAX_CONTROL_DETAIL_BYTES: usize = 1024;

/// Largest rounded-corner square an otherwise opaque window may leave out of
/// its opaque region and still count as opaque for automatic blur. GTK,
/// Chromium and Firefox subtract a radius×radius square per corner from the
/// opaque region of a rounded CSD window.
const OPAQUE_WINDOW_CORNER_TOLERANCE: u32 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlurAssignmentSource {
    Client,
    WaylandAuto,
    WindowRule,
    LayerRule,
}

impl BlurAssignmentSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::WaylandAuto => "wayland_auto",
            Self::WindowRule => "window_rule",
            Self::LayerRule => "layer_rule",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedBlurAssignment {
    pub source: BlurAssignmentSource,
    pub anchor_scope: EffectAnchorScope,
    pub target_surface_id: u32,
    pub region: EffectRegion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BlurAssignmentDecision {
    source: BlurAssignmentSource,
    anchor_scope: EffectAnchorScope,
}

#[derive(Debug)]
pub struct BlurAssignmentResolver {
    config: BlurPolicyConfig,
    rules: CompiledBlurRules,
    renderer_supported: bool,
    generation: u64,
    config_path: String,
    last_reload_error: Option<String>,
}

impl Default for BlurAssignmentResolver {
    fn default() -> Self {
        Self::from_config(BlurPolicyConfig::default(), false).expect("built-in blur policy")
    }
}

impl BlurAssignmentResolver {
    pub fn from_config(
        config: BlurPolicyConfig,
        renderer_supported: bool,
    ) -> Result<Self, crate::blur_policy::BlurRuleCompileError> {
        let rules = CompiledBlurRules::compile(&config.window_rules, &config.layer_rules)?;
        Ok(Self {
            config,
            rules,
            renderer_supported,
            generation: 1,
            config_path: String::new(),
            last_reload_error: None,
        })
    }

    pub fn from_snapshot(
        config: BlurPolicyConfig,
        renderer_supported: bool,
    ) -> Result<Self, crate::blur_policy::BlurRuleCompileError> {
        Self::from_config(config, renderer_supported)
    }

    pub fn config(&self) -> BlurPolicyConfig {
        self.config.clone()
    }

    pub fn snapshot(&self) -> BlurPolicySnapshot {
        self.status(BlurAssignmentCounts::default())
    }

    pub fn status(&self, counts: BlurAssignmentCounts) -> BlurPolicySnapshot {
        BlurPolicySnapshot {
            enabled: self.config.enabled,
            renderer_supported: self.renderer_supported,
            generation: self.generation,
            wayland_mode: self.config.applications.wayland,
            xwayland_mode: self.config.applications.xwayland,
            auto_fullscreen: self.config.applications.auto_fullscreen,
            layer_default: self.config.layers.default,
            window_rule_count: self.config.window_rules.len() as u32,
            layer_rule_count: self.config.layer_rules.len() as u32,
            active_assignment_count: counts.client
                + counts.wayland_auto
                + counts.window_rule
                + counts.layer_rule,
            assignment_counts_by_source: counts,
            config_path: self.config_path.clone(),
            last_reload_error: self.last_reload_error.clone(),
            assignments: Vec::new(),
        }
    }

    pub fn set_renderer_supported(&mut self, supported: bool) -> bool {
        if self.renderer_supported == supported {
            return false;
        }
        self.renderer_supported = supported;
        true
    }

    pub fn replace_config(
        &mut self,
        config: BlurPolicyConfig,
    ) -> Result<bool, crate::blur_policy::BlurRuleCompileError> {
        let rules = CompiledBlurRules::compile(&config.window_rules, &config.layer_rules)?;
        let changed = self.config != config;
        if changed {
            self.generation = self.generation.saturating_add(1).max(1);
        }
        self.config = config;
        self.rules = rules;
        self.last_reload_error = None;
        Ok(changed)
    }

    pub fn replace_snapshot(
        &mut self,
        config: BlurPolicyConfig,
    ) -> Result<bool, crate::blur_policy::BlurRuleCompileError> {
        self.replace_config(config)
    }

    pub fn set_config_path(&mut self, path: &Path) {
        self.config_path = bounded_text(path.display().to_string());
    }
    pub fn set_last_error(&mut self, error: Option<String>) {
        self.last_reload_error = error.map(bounded_text);
    }

    pub fn resolve_client_request(&self, committed: bool) -> BlurAssignment {
        if self.renderer_supported && self.config.enabled && committed {
            BlurAssignment::ClientExact
        } else {
            BlurAssignment::None
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_window(
        &self,
        app_id: Option<&str>,
        title: Option<&str>,
        backend: BlurBackend,
        alpha_capability: SurfaceAlphaCapability,
        full_opaque: bool,
        fullscreen: bool,
        client_request_committed: bool,
    ) -> BlurAssignment {
        self.resolve_window_decision(
            app_id,
            title,
            backend,
            alpha_capability,
            full_opaque,
            fullscreen,
            client_request_committed,
        )
        .map_or(BlurAssignment::None, |decision| {
            if decision.source == BlurAssignmentSource::Client {
                BlurAssignment::ClientExact
            } else {
                BlurAssignment::CompositorSynthesized
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_window_assignment(
        &self,
        target_surface_id: u32,
        client_region: EffectRegion,
        candidate_region: EffectRegion,
        opaque_region: &EffectRegion,
        full_opaque: bool,
        app_id: Option<&str>,
        title: Option<&str>,
        backend: BlurBackend,
        alpha_capability: SurfaceAlphaCapability,
        fullscreen: bool,
        client_request_committed: bool,
    ) -> Option<ResolvedBlurAssignment> {
        let decision = self.resolve_window_decision(
            app_id,
            title,
            backend,
            alpha_capability,
            full_opaque,
            fullscreen,
            client_request_committed,
        )?;
        let region = match (backend, decision.source) {
            (
                BlurBackend::Wayland,
                BlurAssignmentSource::WaylandAuto | BlurAssignmentSource::WindowRule,
            ) => candidate_region,
            (_, BlurAssignmentSource::Client) => client_region,
            _ => candidate_region.subtract(opaque_region),
        };
        self.materialize_assignment(target_surface_id, region, decision)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_layer_assignment(
        &self,
        target_surface_id: u32,
        client_region: EffectRegion,
        candidate_region: EffectRegion,
        opaque_region: &EffectRegion,
        full_opaque: bool,
        namespace: &str,
        alpha_capability: SurfaceAlphaCapability,
        fullscreen: bool,
        client_request_committed: bool,
    ) -> Option<ResolvedBlurAssignment> {
        let matching_action = self
            .rules
            .last_layer_action(crate::blur_policy::BlurLayerTarget { namespace });
        let decision = self.resolve_decision(
            BlurTargetKind::Layer,
            matching_action,
            alpha_capability,
            full_opaque,
            fullscreen,
            client_request_committed,
            self.config.layers.default == BlurLayerMode::ClientOnly
                || matching_action == Some(BlurRuleAction::Enable),
            true,
            false,
        )?;
        let region = if decision.source == BlurAssignmentSource::Client {
            client_region
        } else {
            candidate_region.subtract(opaque_region)
        };
        self.materialize_assignment(target_surface_id, region, decision)
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_window_decision(
        &self,
        app_id: Option<&str>,
        title: Option<&str>,
        backend: BlurBackend,
        alpha_capability: SurfaceAlphaCapability,
        full_opaque: bool,
        fullscreen: bool,
        client_request_committed: bool,
    ) -> Option<BlurAssignmentDecision> {
        let (client_allowed, enable_allowed, automatic_eligible) = match backend {
            BlurBackend::Wayland => (
                true,
                self.config.applications.wayland != BlurApplicationMode::Disabled,
                self.config.applications.wayland == BlurApplicationMode::Auto,
            ),
            BlurBackend::Xwayland => (
                false,
                self.config.applications.xwayland == BlurXwaylandMode::RulesOnly,
                false,
            ),
        };
        self.resolve_decision(
            BlurTargetKind::Window,
            self.rules.last_window_action(BlurWindowTarget {
                app_id,
                title,
                backend,
            }),
            alpha_capability,
            full_opaque,
            fullscreen,
            client_request_committed,
            client_allowed,
            enable_allowed,
            automatic_eligible,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_decision(
        &self,
        kind: BlurTargetKind,
        matching_action: Option<BlurRuleAction>,
        alpha_capability: SurfaceAlphaCapability,
        full_opaque: bool,
        fullscreen: bool,
        client_request_committed: bool,
        client_allowed: bool,
        enable_allowed: bool,
        automatic_eligible: bool,
    ) -> Option<BlurAssignmentDecision> {
        if !self.renderer_supported || !self.config.enabled {
            return None;
        }
        if matching_action == Some(BlurRuleAction::Disable) {
            return None;
        }
        if client_request_committed && client_allowed {
            return Some(BlurAssignmentDecision {
                source: BlurAssignmentSource::Client,
                anchor_scope: EffectAnchorScope::Surface,
            });
        }
        if matching_action == Some(BlurRuleAction::Enable) && enable_allowed {
            return Some(BlurAssignmentDecision {
                source: if kind == BlurTargetKind::Window {
                    BlurAssignmentSource::WindowRule
                } else {
                    BlurAssignmentSource::LayerRule
                },
                anchor_scope: if kind == BlurTargetKind::Window {
                    EffectAnchorScope::VisualGroup
                } else {
                    EffectAnchorScope::Surface
                },
            });
        }
        if kind == BlurTargetKind::Layer || !automatic_eligible {
            return None;
        }
        (alpha_capability == SurfaceAlphaCapability::AlphaCapable
            && !full_opaque
            && (!fullscreen || self.config.applications.auto_fullscreen))
            .then_some(BlurAssignmentDecision {
                source: BlurAssignmentSource::WaylandAuto,
                anchor_scope: EffectAnchorScope::VisualGroup,
            })
    }

    fn materialize_assignment(
        &self,
        target_surface_id: u32,
        region: EffectRegion,
        decision: BlurAssignmentDecision,
    ) -> Option<ResolvedBlurAssignment> {
        (!region.is_empty()).then_some(ResolvedBlurAssignment {
            source: decision.source,
            anchor_scope: decision.anchor_scope,
            target_surface_id,
            region,
        })
    }
}

fn bounded_text(text: String) -> String {
    if text.len() <= MAX_CONTROL_DETAIL_BYTES {
        return text;
    }
    let mut end = MAX_CONTROL_DETAIL_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn synthetic_wayland_window_candidate(
    raw_surface_origin: (i32, i32),
    raw_surface_candidate: &EffectRegion,
    committed_geometry: Option<XdgWindowGeometry>,
) -> EffectRegion {
    let Some(geometry) = committed_geometry else {
        return raw_surface_candidate.clone();
    };
    let Some(x) = raw_surface_origin.0.checked_add(geometry.x) else {
        return raw_surface_candidate.clone();
    };
    let Some(y) = raw_surface_origin.1.checked_add(geometry.y) else {
        return raw_surface_candidate.clone();
    };
    let Ok(width) = u32::try_from(geometry.width) else {
        return raw_surface_candidate.clone();
    };
    let Ok(height) = u32::try_from(geometry.height) else {
        return raw_surface_candidate.clone();
    };

    EffectRect::new(x, y, width, height)
        .map(EffectRegion::from_rect)
        .unwrap_or_else(|| raw_surface_candidate.clone())
}

/// Whether `opaque` covers the visible window `candidate` except, at most,
/// its rounded corners. A CSD window's surface also carries its shadow, so
/// its opaque region never covers the whole surface even when every visible
/// window pixel is opaque.
fn opaque_region_covers_window(candidate: &EffectRegion, opaque: &EffectRegion) -> bool {
    if opaque.is_empty() {
        return false;
    }
    let Some(bounds) = candidate.bounding_rect() else {
        return false;
    };
    let uncovered = candidate.subtract(opaque);
    if uncovered.is_empty() {
        return true;
    }
    let radius = OPAQUE_WINDOW_CORNER_TOLERANCE
        .min(bounds.width / 2)
        .min(bounds.height / 2);
    let far_x = bounds.right() - radius as i32;
    let far_y = bounds.bottom() - radius as i32;
    let corners = [
        (bounds.x, bounds.y),
        (far_x, bounds.y),
        (bounds.x, far_y),
        (far_x, far_y),
    ]
    .map(|(x, y)| EffectRect::new(x, y, radius, radius));
    uncovered.rects().iter().all(|rect| {
        corners
            .iter()
            .flatten()
            .any(|corner| corner.contains_rect(*rect))
    })
}

/// Whether the client already rounds its own window corners: `opaque` covers
/// the visible window `candidate` except for corner squares that it leaves
/// out (a square opaque window has no uncovered corner and returns false).
pub(in crate::compositor) fn opaque_region_leaves_rounded_corners(
    candidate: &EffectRegion,
    opaque: &EffectRegion,
) -> bool {
    opaque_region_covers_window(candidate, opaque) && !candidate.subtract(opaque).is_empty()
}

impl super::CompositorState {
    pub(in crate::compositor) fn blur_assignment_for_surface(
        &self,
        surface: &RenderableSurface,
        surface_data: &SurfaceData,
        origin: (i32, i32),
    ) -> Option<ResolvedBlurAssignment> {
        let root_surface_id = self.root_surface_id_for_surface(surface.surface_id);
        let opaque = surface.opaque_region();
        let full_opaque = matches!(opaque, SurfaceOpaqueRegion::Full);
        let fullscreen = self
            .fullscreen_presentation
            .is_some_and(|state| state.owner_root_surface_id == root_surface_id);
        let client_request_committed = !surface_data.committed_background_effect().ops().is_empty();
        let raw_surface_candidate =
            EffectRect::new(origin.0, origin.1, surface.width, surface.height)
                .map(EffectRegion::from_rect)?;
        let client_region = crate::compositor::effects::background_effect_output_region(
            &surface_data.committed_background_effect(),
            origin,
            surface.width,
            surface.height,
        );
        let opaque_region = opaque_effect_region(&opaque, origin);
        if let Some(layer) = self.layer_surfaces.get(&root_surface_id) {
            return self.blur_assignment.resolve_layer_assignment(
                surface.surface_id,
                client_region,
                raw_surface_candidate,
                &opaque_region,
                full_opaque,
                &layer.namespace,
                surface.buffer.alpha_capability(),
                fullscreen,
                client_request_committed,
            );
        }
        let Some(window) = self
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.desktop_windows.get(&window_id))
        else {
            return (self
                .blur_assignment
                .resolve_client_request(client_request_committed)
                == BlurAssignment::ClientExact
                && !client_region.is_empty())
            .then_some(ResolvedBlurAssignment {
                source: BlurAssignmentSource::Client,
                anchor_scope: EffectAnchorScope::Surface,
                target_surface_id: surface.surface_id,
                region: client_region,
            });
        };
        let backend = match window.backend {
            // X11 windows proxied by xwayland-satellite follow the XWayland policy.
            WindowBackend::Xdg(_) if window.x11_proxy_client => BlurBackend::Xwayland,
            WindowBackend::Xdg(_) => BlurBackend::Wayland,
            WindowBackend::X11(_) => BlurBackend::Xwayland,
        };
        let window_candidate = match backend {
            BlurBackend::Wayland => synthetic_wayland_window_candidate(
                origin,
                &raw_surface_candidate,
                self.effective_xdg_window_geometry(root_surface_id)
                    .map(|geometry| geometry.geometry),
            ),
            BlurBackend::Xwayland => raw_surface_candidate,
        };
        let window_opaque = full_opaque
            || (backend == BlurBackend::Wayland
                && opaque_region_covers_window(&window_candidate, &opaque_region));
        self.blur_assignment.resolve_window_assignment(
            surface.surface_id,
            client_region,
            window_candidate,
            &opaque_region,
            window_opaque,
            window.metadata.app_id.as_deref(),
            window.metadata.title.as_deref(),
            backend,
            surface.buffer.alpha_capability(),
            fullscreen,
            client_request_committed,
        )
    }

    /// Every surface in the active scene that currently receives blur.
    fn active_blur_assignments(&self) -> Vec<(u32, ResolvedBlurAssignment)> {
        let mut assignments = Vec::new();
        for (surface, origin) in self
            .active_scene_surfaces()
            .iter()
            .zip(self.active_scene_surface_origins())
        {
            let Some(surface_resource) = self.surface_resource_by_id(surface.surface_id) else {
                continue;
            };
            let Some(surface_data) = surface_resource.data::<SurfaceData>() else {
                continue;
            };
            let client_request_committed =
                !surface_data.committed_background_effect().ops().is_empty();
            if self.root_surface_id_for_surface(surface.surface_id) != surface.surface_id
                && !client_request_committed
            {
                continue;
            }
            let Some(assignment) = self.blur_assignment_for_surface(surface, surface_data, *origin)
            else {
                continue;
            };
            if !self.is_effective_blur_assignment(&assignment) {
                continue;
            }
            assignments.push((surface.surface_id, assignment));
        }
        assignments
    }

    fn describe_blur_assignment(
        &self,
        surface_id: u32,
        assignment: &ResolvedBlurAssignment,
    ) -> crate::blur_policy::BlurAssignmentEntry {
        let root_surface_id = self.root_surface_id_for_surface(surface_id);
        let mut entry = crate::blur_policy::BlurAssignmentEntry {
            surface_id,
            kind: "surface".to_string(),
            backend: None,
            name: None,
            title: None,
            source: assignment.source.as_str().to_string(),
        };
        if let Some(layer) = self.layer_surfaces.get(&root_surface_id) {
            entry.kind = "layer".to_string();
            entry.name = Some(layer.namespace.clone());
        } else if let Some(window) = self
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.desktop_windows.get(&window_id))
        {
            entry.kind = "window".to_string();
            entry.backend = Some(
                match window.backend {
                    WindowBackend::Xdg(_) if window.x11_proxy_client => "satellite",
                    WindowBackend::Xdg(_) => "wayland",
                    WindowBackend::X11(_) => "xwayland",
                }
                .to_string(),
            );
            entry.name = window.metadata.app_id.clone();
            entry.title = window.metadata.title.clone();
        }
        entry
    }

    pub(in crate::compositor) fn blur_policy_snapshot(
        &self,
    ) -> crate::blur_policy::BlurPolicySnapshot {
        let assignments = self.active_blur_assignments();
        let mut counts = BlurAssignmentCounts::default();
        for (_, assignment) in &assignments {
            match assignment.source {
                BlurAssignmentSource::Client => counts.client += 1,
                BlurAssignmentSource::WaylandAuto => counts.wayland_auto += 1,
                BlurAssignmentSource::WindowRule => counts.window_rule += 1,
                BlurAssignmentSource::LayerRule => counts.layer_rule += 1,
            }
        }
        let mut snapshot = self.blur_assignment.status(counts);
        snapshot.assignments = assignments
            .iter()
            .map(|(surface_id, assignment)| self.describe_blur_assignment(*surface_id, assignment))
            .collect();
        snapshot
    }

    pub(in crate::compositor) fn reload_blur_policy_from_disk(
        &mut self,
    ) -> Result<crate::blur_policy::BlurPolicySnapshot, String> {
        let fallback_path = crate::blur_policy::config_path();
        let (path, config) = match crate::blur_policy::load() {
            Ok(value) => value,
            Err(error) => {
                let error = error.to_string();
                self.blur_assignment.set_config_path(&fallback_path);
                self.blur_assignment.set_last_error(Some(error.clone()));
                return Err(error);
            }
        };
        self.blur_assignment.set_config_path(&path);
        let changed = match self.blur_assignment.replace_config(config) {
            Ok(changed) => changed,
            Err(error) => {
                let error = error.to_string();
                self.blur_assignment.set_last_error(Some(error.clone()));
                return Err(error);
            }
        };
        if changed {
            self.advance_render_generation_with_scene_effect(
                super::RenderGenerationCause::EffectBinding,
                true,
            );
            self.refresh_effect_scene_summary();
        }
        Ok(self.blur_policy_snapshot())
    }
}

pub(in crate::compositor) fn opaque_effect_region(
    region: &SurfaceOpaqueRegion,
    origin: (i32, i32),
) -> EffectRegion {
    let SurfaceOpaqueRegion::Partial(rects) = region else {
        return EffectRegion::empty();
    };
    let mut output = EffectRegion::empty();
    for rect in rects {
        let Some(x) = i64::from(origin.0).checked_add(i64::from(rect.x())) else {
            continue;
        };
        let Some(y) = i64::from(origin.1).checked_add(i64::from(rect.y())) else {
            continue;
        };
        let Some(rect) = EffectRect::new(x as i32, y as i32, rect.width(), rect.height()) else {
            continue;
        };
        output.push(rect);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blur_policy::{BlurLayerMatch, BlurLayerRule, BlurWindowMatch, BlurWindowRule};

    fn resolver() -> BlurAssignmentResolver {
        BlurAssignmentResolver::from_config(BlurPolicyConfig::default(), true).unwrap()
    }
    fn window_rule(action: BlurRuleAction) -> BlurWindowRule {
        BlurWindowRule {
            name: format!("rule-{action:?}"),
            matcher: BlurWindowMatch {
                app_id: Some("org.example.app".to_string()),
                title: None,
                backend: None,
            },
            action,
        }
    }

    #[test]
    fn synthetic_wayland_candidate_preserves_negative_offsets_and_falls_back_when_invalid() {
        let raw_candidate = EffectRegion::from_rect(EffectRect::new(100, 100, 120, 100).unwrap());
        let negative_offset = XdgWindowGeometry {
            x: 0,
            y: -24,
            width: 944,
            height: 526,
        };

        assert_eq!(
            synthetic_wayland_window_candidate((100, 100), &raw_candidate, Some(negative_offset),)
                .rects(),
            &[EffectRect::new(100, 76, 944, 526).unwrap()],
            "negative offsets and extents outside the raw root surface must be preserved"
        );
        assert_eq!(
            synthetic_wayland_window_candidate((100, 100), &raw_candidate, None),
            raw_candidate,
            "implicit or absent geometry must preserve the existing raw candidate"
        );

        let overflowing_offset = XdgWindowGeometry {
            x: 1,
            y: 0,
            width: 100,
            height: 70,
        };
        assert_eq!(
            synthetic_wayland_window_candidate(
                (i32::MAX, 100),
                &raw_candidate,
                Some(overflowing_offset),
            ),
            raw_candidate,
            "an overflowing translated origin must fall back to the raw candidate"
        );

        let invalid_extent = XdgWindowGeometry {
            x: 0,
            y: 0,
            width: -1,
            height: 70,
        };
        assert_eq!(
            synthetic_wayland_window_candidate((100, 100), &raw_candidate, Some(invalid_extent),),
            raw_candidate,
            "an invalid extent must fall back to the raw candidate"
        );
    }

    #[test]
    fn wayland_window_rule_region_is_independent_of_partial_opaque_hint() {
        let raw_candidate = EffectRegion::from_rect(EffectRect::new(100, 100, 120, 100).unwrap());
        let candidate = synthetic_wayland_window_candidate(
            (100, 100),
            &raw_candidate,
            Some(XdgWindowGeometry {
                x: 10,
                y: 12,
                width: 100,
                height: 70,
            }),
        );
        let mut resolver = resolver();
        let mut config = resolver.config();
        config.applications.wayland = BlurApplicationMode::RulesOnly;
        config.window_rules = vec![window_rule(BlurRuleAction::Enable)];
        resolver.replace_config(config).unwrap();
        let opaque = EffectRegion::from_rect(EffectRect::new(130, 125, 30, 20).unwrap());

        let assignment = resolver
            .resolve_window_assignment(
                1,
                EffectRegion::empty(),
                candidate,
                &opaque,
                false,
                Some("org.example.app"),
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::Opaque,
                false,
                false,
            )
            .unwrap();

        assert_eq!(assignment.source, BlurAssignmentSource::WindowRule);
        assert_eq!(assignment.anchor_scope, EffectAnchorScope::VisualGroup);
        assert_eq!(
            assignment.region.rects(),
            &[EffectRect::new(110, 112, 100, 70).unwrap()]
        );
    }

    #[test]
    fn precedence_and_v1_modes_are_enforced() {
        let r = resolver();
        assert_eq!(
            r.resolve_window(
                None,
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::AlphaCapable,
                false,
                false,
                false
            ),
            BlurAssignment::CompositorSynthesized
        );
        assert_eq!(
            r.resolve_window(
                None,
                None,
                BlurBackend::Xwayland,
                SurfaceAlphaCapability::AlphaCapable,
                false,
                false,
                false
            ),
            BlurAssignment::None
        );
        assert_eq!(
            r.resolve_window(
                None,
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::Unknown,
                true,
                true,
                true
            ),
            BlurAssignment::ClientExact
        );
        assert_eq!(
            r.resolve_window(
                None,
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::AlphaCapable,
                false,
                true,
                false
            ),
            BlurAssignment::CompositorSynthesized
        );
    }

    #[test]
    fn fullscreen_auto_blur_uses_default_and_honors_explicit_opt_out() {
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let empty = EffectRegion::empty();
        let default = resolver();
        let default_fullscreen = default
            .resolve_window_assignment(
                6,
                empty.clone(),
                candidate.clone(),
                &empty,
                false,
                Some("org.example.app"),
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::AlphaCapable,
                true,
                false,
            )
            .expect("default Wayland auto blur remains enabled in fullscreen");
        assert_eq!(default_fullscreen.source, BlurAssignmentSource::WaylandAuto);

        let mut config = BlurPolicyConfig::default();
        config.applications.auto_fullscreen = false;
        let explicit_opt_out = BlurAssignmentResolver::from_config(config, true).unwrap();
        assert!(
            explicit_opt_out
                .resolve_window_assignment(
                    7,
                    empty.clone(),
                    candidate.clone(),
                    &empty,
                    false,
                    Some("org.example.app"),
                    None,
                    BlurBackend::Wayland,
                    SurfaceAlphaCapability::AlphaCapable,
                    true,
                    false,
                )
                .is_none(),
            "explicit auto_fullscreen=false suppresses automatic blur in fullscreen"
        );
        let outside_fullscreen = explicit_opt_out
            .resolve_window_assignment(
                8,
                empty.clone(),
                candidate,
                &empty,
                false,
                Some("org.example.app"),
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::AlphaCapable,
                false,
                false,
            )
            .expect("explicit opt-out still permits normal-window auto blur");
        assert_eq!(outside_fullscreen.source, BlurAssignmentSource::WaylandAuto);
    }

    #[test]
    fn explicit_rules_preserve_window_and_layer_scopes() {
        let mut r = resolver();
        let mut config = r.config();
        config.window_rules = vec![window_rule(BlurRuleAction::Enable)];
        config.layer_rules = vec![BlurLayerRule {
            name: "waybar".to_string(),
            matcher: BlurLayerMatch {
                namespace: Some("^waybar$".to_string()),
            },
            action: BlurRuleAction::Enable,
        }];
        r.replace_config(config).unwrap();
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 20).unwrap());
        let empty = EffectRegion::empty();
        let window = r
            .resolve_window_assignment(
                1,
                empty.clone(),
                candidate.clone(),
                &empty,
                false,
                Some("org.example.app"),
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::Opaque,
                true,
                false,
            )
            .unwrap();
        assert_eq!(window.source, BlurAssignmentSource::WindowRule);
        assert_eq!(window.anchor_scope, EffectAnchorScope::VisualGroup);
        let layer = r
            .resolve_layer_assignment(
                2,
                empty,
                candidate,
                &EffectRegion::empty(),
                false,
                "waybar",
                SurfaceAlphaCapability::Opaque,
                false,
                false,
            )
            .unwrap();
        assert_eq!(layer.source, BlurAssignmentSource::LayerRule);
        assert_eq!(layer.anchor_scope, EffectAnchorScope::Surface);
    }

    #[test]
    fn opaque_region_covering_window_minus_rounded_corners_counts_as_opaque() {
        // A CSD window at (100, 100) 200x150 inside a larger shadowed surface.
        let window = EffectRegion::from_rect(EffectRect::new(100, 100, 200, 150).unwrap());
        let mut rounded = EffectRegion::empty();
        rounded.push(EffectRect::new(112, 100, 176, 12).unwrap());
        rounded.push(EffectRect::new(100, 112, 200, 126).unwrap());
        rounded.push(EffectRect::new(112, 238, 176, 12).unwrap());
        assert!(opaque_region_covers_window(&window, &rounded));

        let mut whole_surface = EffectRegion::empty();
        whole_surface.push(EffectRect::new(80, 80, 240, 190).unwrap());
        assert!(opaque_region_covers_window(&window, &whole_surface));

        // Only a region that leaves the corners out is a self-rounded client.
        assert!(opaque_region_leaves_rounded_corners(&window, &rounded));
        assert!(!opaque_region_leaves_rounded_corners(
            &window,
            &whole_surface
        ));
        assert!(!opaque_region_leaves_rounded_corners(
            &window,
            &EffectRegion::empty()
        ));
    }

    #[test]
    fn translucent_window_areas_keep_automatic_blur() {
        let window = EffectRegion::from_rect(EffectRect::new(0, 0, 200, 150).unwrap());
        assert!(!opaque_region_covers_window(
            &window,
            &EffectRegion::empty()
        ));

        // Opaque content with a translucent sidebar.
        let content = EffectRegion::from_rect(EffectRect::new(60, 0, 140, 150).unwrap());
        assert!(!opaque_region_covers_window(&window, &content));

        // Opaque except a translucent title strip spanning the full width.
        let below_title = EffectRegion::from_rect(EffectRect::new(0, 12, 200, 138).unwrap());
        assert!(!opaque_region_covers_window(&window, &below_title));

        // Corner holes larger than any rounded-corner radius.
        let mut big_corners = EffectRegion::empty();
        big_corners.push(EffectRect::new(40, 0, 120, 40).unwrap());
        big_corners.push(EffectRect::new(0, 40, 200, 70).unwrap());
        big_corners.push(EffectRect::new(40, 110, 120, 40).unwrap());
        assert!(!opaque_region_covers_window(&window, &big_corners));
    }

    #[test]
    fn wayland_auto_region_is_independent_of_partial_opaque_hint() {
        let r = resolver();
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let opaque = EffectRegion::from_rect(EffectRect::new(20, 20, 60, 40).unwrap());
        let auto = r
            .resolve_window_assignment(
                3,
                EffectRegion::empty(),
                candidate.clone(),
                &opaque,
                false,
                None,
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::AlphaCapable,
                false,
                false,
            )
            .unwrap();
        assert_eq!(auto.source, BlurAssignmentSource::WaylandAuto);
        assert_eq!(auto.anchor_scope, EffectAnchorScope::VisualGroup);
        assert_eq!(auto.region, candidate);
    }

    #[test]
    fn client_exact_region_remains_surface_scoped() {
        let r = resolver();
        let client_region = EffectRegion::from_rect(EffectRect::new(5, 6, 30, 40).unwrap());
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let opaque = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let client = r
            .resolve_window_assignment(
                4,
                client_region.clone(),
                candidate,
                &opaque,
                true,
                None,
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::Unknown,
                false,
                true,
            )
            .unwrap();
        assert_eq!(client.source, BlurAssignmentSource::Client);
        assert_eq!(client.anchor_scope, EffectAnchorScope::Surface);
        assert_eq!(client.region, client_region);
    }

    #[test]
    fn xwayland_window_rule_preserves_current_opaque_behavior() {
        let config = BlurPolicyConfig {
            window_rules: vec![BlurWindowRule {
                name: "xwayland-rule".to_string(),
                matcher: BlurWindowMatch {
                    app_id: Some("org.example.app".to_string()),
                    title: None,
                    backend: Some(BlurBackend::Xwayland),
                },
                action: BlurRuleAction::Enable,
            }],
            ..BlurPolicyConfig::default()
        };
        let resolver = BlurAssignmentResolver::from_config(config, true).unwrap();
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let opaque = EffectRegion::from_rect(EffectRect::new(40, 30, 20, 20).unwrap());
        let assignment = resolver
            .resolve_window_assignment(
                5,
                EffectRegion::empty(),
                candidate,
                &opaque,
                false,
                Some("org.example.app"),
                None,
                BlurBackend::Xwayland,
                SurfaceAlphaCapability::Opaque,
                false,
                false,
            )
            .unwrap();

        assert_eq!(assignment.source, BlurAssignmentSource::WindowRule);
        assert_eq!(assignment.anchor_scope, EffectAnchorScope::VisualGroup);
        assert!(!assignment.region.contains_point(50, 40));
        assert!(assignment.region.contains_point(10, 10));
    }

    #[test]
    fn layer_rule_preserves_current_opaque_behavior() {
        let config = BlurPolicyConfig {
            layer_rules: vec![BlurLayerRule {
                name: "waybar".to_string(),
                matcher: BlurLayerMatch {
                    namespace: Some("^waybar$".to_string()),
                },
                action: BlurRuleAction::Enable,
            }],
            ..BlurPolicyConfig::default()
        };
        let resolver = BlurAssignmentResolver::from_config(config, true).unwrap();
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let opaque = EffectRegion::from_rect(EffectRect::new(40, 30, 20, 20).unwrap());
        let assignment = resolver
            .resolve_layer_assignment(
                6,
                EffectRegion::empty(),
                candidate,
                &opaque,
                false,
                "waybar",
                SurfaceAlphaCapability::Opaque,
                false,
                false,
            )
            .unwrap();

        assert_eq!(assignment.source, BlurAssignmentSource::LayerRule);
        assert_eq!(assignment.anchor_scope, EffectAnchorScope::Surface);
        assert!(!assignment.region.contains_point(50, 40));
        assert!(assignment.region.contains_point(10, 10));
    }

    #[test]
    fn full_opaque_still_disables_wayland_auto_but_not_an_explicit_window_rule() {
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let empty = EffectRegion::empty();
        let automatic = resolver();
        assert!(automatic.config().applications.auto_fullscreen);
        assert!(
            automatic
                .resolve_window_assignment(
                    7,
                    empty.clone(),
                    candidate.clone(),
                    &empty,
                    true,
                    Some("org.example.app"),
                    None,
                    BlurBackend::Wayland,
                    SurfaceAlphaCapability::AlphaCapable,
                    true,
                    false,
                )
                .is_none(),
            "a fully opaque surface remains ineligible for automatic blur"
        );

        let explicit = BlurAssignmentResolver::from_config(
            BlurPolicyConfig {
                applications: crate::blur_policy::BlurApplicationPolicy {
                    wayland: BlurApplicationMode::RulesOnly,
                    ..crate::blur_policy::BlurApplicationPolicy::default()
                },
                window_rules: vec![window_rule(BlurRuleAction::Enable)],
                ..BlurPolicyConfig::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(
            explicit
                .resolve_window_assignment(
                    8,
                    empty,
                    candidate,
                    &EffectRegion::empty(),
                    true,
                    Some("org.example.app"),
                    None,
                    BlurBackend::Wayland,
                    SurfaceAlphaCapability::Opaque,
                    true,
                    false,
                )
                .unwrap()
                .source,
            BlurAssignmentSource::WindowRule
        );
    }

    #[test]
    fn wayland_modes_have_distinct_runtime_behavior() {
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let empty = EffectRegion::empty();

        for mode in [BlurApplicationMode::Auto, BlurApplicationMode::RulesOnly] {
            let mut config = BlurPolicyConfig::default();
            config.applications.wayland = mode;
            let resolver = BlurAssignmentResolver::from_config(config, true).unwrap();
            let client = resolver
                .resolve_window_assignment(
                    1,
                    candidate.clone(),
                    candidate.clone(),
                    &empty,
                    false,
                    Some("org.example.app"),
                    None,
                    BlurBackend::Wayland,
                    SurfaceAlphaCapability::AlphaCapable,
                    false,
                    true,
                )
                .unwrap();
            assert_eq!(client.source, BlurAssignmentSource::Client);
        }

        let mut config = BlurPolicyConfig::default();
        config.applications.wayland = BlurApplicationMode::Auto;
        let resolver = BlurAssignmentResolver::from_config(config, true).unwrap();
        let automatic = resolver
            .resolve_window_assignment(
                2,
                empty.clone(),
                candidate.clone(),
                &empty,
                false,
                Some("org.example.app"),
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::AlphaCapable,
                false,
                false,
            )
            .unwrap();
        assert_eq!(automatic.source, BlurAssignmentSource::WaylandAuto);

        let mut config = BlurPolicyConfig::default();
        config.applications.wayland = BlurApplicationMode::RulesOnly;
        let resolver = BlurAssignmentResolver::from_config(config, true).unwrap();
        assert!(
            resolver
                .resolve_window_assignment(
                    3,
                    empty.clone(),
                    candidate.clone(),
                    &empty,
                    false,
                    Some("org.example.app"),
                    None,
                    BlurBackend::Wayland,
                    SurfaceAlphaCapability::AlphaCapable,
                    false,
                    false,
                )
                .is_none()
        );

        let mut config = BlurPolicyConfig::default();
        config.applications.wayland = BlurApplicationMode::Disabled;
        config.window_rules = vec![window_rule(BlurRuleAction::Enable)];
        let resolver = BlurAssignmentResolver::from_config(config, true).unwrap();
        let client = resolver
            .resolve_window_assignment(
                4,
                candidate.clone(),
                candidate.clone(),
                &empty,
                false,
                Some("org.example.app"),
                None,
                BlurBackend::Wayland,
                SurfaceAlphaCapability::Opaque,
                false,
                true,
            )
            .unwrap();
        assert_eq!(client.source, BlurAssignmentSource::Client);
        assert!(
            resolver
                .resolve_window_assignment(
                    5,
                    empty,
                    candidate,
                    &EffectRegion::empty(),
                    false,
                    Some("org.example.app"),
                    None,
                    BlurBackend::Wayland,
                    SurfaceAlphaCapability::Opaque,
                    false,
                    false,
                )
                .is_none()
        );
    }

    #[test]
    fn xwayland_modes_control_rule_synthesized_blur() {
        let mut config = BlurPolicyConfig {
            window_rules: vec![BlurWindowRule {
                name: "xwayland-rule".to_string(),
                matcher: BlurWindowMatch {
                    app_id: Some("org.example.app".to_string()),
                    title: None,
                    backend: Some(BlurBackend::Xwayland),
                },
                action: BlurRuleAction::Enable,
            }],
            ..BlurPolicyConfig::default()
        };
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let empty = EffectRegion::empty();
        let resolver = BlurAssignmentResolver::from_config(config.clone(), true).unwrap();
        assert_eq!(
            resolver
                .resolve_window_assignment(
                    1,
                    empty.clone(),
                    candidate.clone(),
                    &empty,
                    false,
                    Some("org.example.app"),
                    None,
                    BlurBackend::Xwayland,
                    SurfaceAlphaCapability::Opaque,
                    false,
                    false,
                )
                .unwrap()
                .source,
            BlurAssignmentSource::WindowRule
        );

        config.applications.xwayland = crate::blur_policy::BlurXwaylandMode::Disabled;
        let resolver = BlurAssignmentResolver::from_config(config, true).unwrap();
        assert!(
            resolver
                .resolve_window_assignment(
                    2,
                    empty,
                    candidate,
                    &EffectRegion::empty(),
                    false,
                    Some("org.example.app"),
                    None,
                    BlurBackend::Xwayland,
                    SurfaceAlphaCapability::Opaque,
                    false,
                    false,
                )
                .is_none()
        );
    }

    #[test]
    fn layer_default_controls_unmatched_clients_but_rules_override_it() {
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 20).unwrap());
        let empty = EffectRegion::empty();

        let resolver = resolver();
        assert_eq!(
            resolver
                .resolve_layer_assignment(
                    1,
                    candidate.clone(),
                    candidate.clone(),
                    &empty,
                    false,
                    "waybar",
                    SurfaceAlphaCapability::Opaque,
                    false,
                    true,
                )
                .unwrap()
                .source,
            BlurAssignmentSource::Client
        );

        let mut config = BlurPolicyConfig::default();
        config.layers.default = crate::blur_policy::BlurLayerMode::Disabled;
        config.layer_rules = vec![BlurLayerRule {
            name: "waybar-enable".to_string(),
            matcher: BlurLayerMatch {
                namespace: Some("^waybar$".to_string()),
            },
            action: BlurRuleAction::Enable,
        }];
        let resolver = BlurAssignmentResolver::from_config(config, true).unwrap();
        assert!(
            resolver
                .resolve_layer_assignment(
                    2,
                    candidate.clone(),
                    candidate.clone(),
                    &empty,
                    false,
                    "other-bar",
                    SurfaceAlphaCapability::Opaque,
                    false,
                    true,
                )
                .is_none()
        );
        assert_eq!(
            resolver
                .resolve_layer_assignment(
                    3,
                    empty.clone(),
                    candidate.clone(),
                    &empty,
                    false,
                    "waybar",
                    SurfaceAlphaCapability::Opaque,
                    false,
                    false,
                )
                .unwrap()
                .source,
            BlurAssignmentSource::LayerRule
        );
        assert_eq!(
            resolver
                .resolve_layer_assignment(
                    4,
                    candidate.clone(),
                    candidate.clone(),
                    &empty,
                    false,
                    "waybar",
                    SurfaceAlphaCapability::Opaque,
                    false,
                    true,
                )
                .unwrap()
                .source,
            BlurAssignmentSource::Client
        );

        let mut disable_config = BlurPolicyConfig::default();
        disable_config.layers.default = crate::blur_policy::BlurLayerMode::Disabled;
        disable_config.layer_rules = vec![BlurLayerRule {
            name: "waybar-disable".to_string(),
            matcher: BlurLayerMatch {
                namespace: Some("^waybar$".to_string()),
            },
            action: BlurRuleAction::Disable,
        }];
        let resolver = BlurAssignmentResolver::from_config(disable_config, true).unwrap();
        assert!(
            resolver
                .resolve_layer_assignment(
                    5,
                    candidate.clone(),
                    candidate,
                    &empty,
                    false,
                    "waybar",
                    SurfaceAlphaCapability::Opaque,
                    false,
                    true,
                )
                .is_none()
        );
    }

    #[test]
    fn invalid_replacement_is_transactional_and_status_is_runtime_only() {
        let mut r = resolver();
        let generation = r.snapshot().generation;
        let mut invalid = r.config();
        invalid.window_rules = vec![
            window_rule(BlurRuleAction::Enable),
            window_rule(BlurRuleAction::Disable),
        ];
        invalid.window_rules[0].matcher.app_id = Some("[".to_string());
        assert!(r.replace_config(invalid).is_err());
        assert_eq!(r.snapshot().generation, generation);
        let status = r.status(BlurAssignmentCounts {
            client: 1,
            wayland_auto: 2,
            window_rule: 3,
            layer_rule: 4,
        });
        let value = serde_json::to_value(status).unwrap();
        assert_eq!(value["active_assignment_count"], 10);
        assert!(value.get("window_rules").is_none());
    }
}
