//! Stable semantic animation identities and built-in capability catalog.

use crate::presentation_animation_policy::PresentationAnimationKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnimationSlot {
    WindowMove,
    WindowResize,
    LayoutReflow,
    WindowMaximize,
    WindowFullscreen,
    WindowOpen,
    WindowClose,
    WindowMinimize,
    WindowRestore,
    WorkspaceSwitch,
    WorkspaceWindowMove,
    SpecialWorkspace,
    /// Mission Control and App Exposé opening and closing.
    WorkspaceOverview,
}

impl AnimationSlot {
    pub const ALL: [Self; 13] = [
        Self::WindowMove,
        Self::WindowResize,
        Self::LayoutReflow,
        Self::WindowMaximize,
        Self::WindowFullscreen,
        Self::WindowOpen,
        Self::WindowClose,
        Self::WindowMinimize,
        Self::WindowRestore,
        Self::WorkspaceSwitch,
        Self::WorkspaceWindowMove,
        Self::SpecialWorkspace,
        Self::WorkspaceOverview,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::WindowMove => "window.move",
            Self::WindowResize => "window.resize",
            Self::LayoutReflow => "layout.reflow",
            Self::WindowMaximize => "window.maximize",
            Self::WindowFullscreen => "window.fullscreen",
            Self::WindowOpen => "window.open",
            Self::WindowClose => "window.close",
            Self::WindowMinimize => "window.minimize",
            Self::WindowRestore => "window.restore",
            Self::WorkspaceSwitch => "workspace.switch",
            Self::WorkspaceWindowMove => "workspace.window-move",
            Self::SpecialWorkspace => "workspace.special",
            Self::WorkspaceOverview => "workspace.overview",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.id() == value)
    }

    pub const fn geometry_kind(self) -> Option<PresentationAnimationKind> {
        match self {
            Self::WindowMove => Some(PresentationAnimationKind::ProgrammaticMove),
            Self::WindowResize => Some(PresentationAnimationKind::ProgrammaticResize),
            Self::LayoutReflow => Some(PresentationAnimationKind::LayoutReflow),
            Self::WindowMaximize => Some(PresentationAnimationKind::MaximizeEnter),
            Self::WindowFullscreen => Some(PresentationAnimationKind::FullscreenEnter),
            _ => None,
        }
    }

    pub const fn from_geometry_kind(kind: PresentationAnimationKind) -> Self {
        match kind {
            PresentationAnimationKind::ProgrammaticMove => Self::WindowMove,
            PresentationAnimationKind::ProgrammaticResize => Self::WindowResize,
            PresentationAnimationKind::LayoutReflow => Self::LayoutReflow,
            PresentationAnimationKind::MaximizeEnter | PresentationAnimationKind::MaximizeExit => {
                Self::WindowMaximize
            }
            PresentationAnimationKind::FullscreenEnter
            | PresentationAnimationKind::FullscreenExit => Self::WindowFullscreen,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnimationEffect {
    None,
    GeometryEase,
    GeometrySpring,
    GeometrySnap,
    /// Old and new content dissolve into each other through a blur while the
    /// window grows or shrinks. Also animates sizes the client picks itself.
    GeometryMorph,
    WindowScale,
    WindowGlide,
    WindowPopin,
    /// Opacity only, like KWin's Fade.
    WindowFade,
    /// In from and out to the nearest output edge, like Hyprland's `slide`.
    WindowSlide,
    /// Opens from a line through the window's middle, like Hyprland's `gnomed`.
    WindowUnfold,
    MinimizeLamp,
    MinimizeSquash,
    WorkspaceSlide,
    /// Workspaces stacked top to bottom, like Hyprland's `slidevert`.
    WorkspaceSlideVertical,
    /// A window moved to another workspace stays on screen while the
    /// workspaces slide beneath it.
    WorkspaceCarry,
    SpecialDrop,
    SpecialSwipe,
    /// The overview's chrome moves with the windows on one spring: the
    /// Spaces bar slides in, the backdrop blurs in.
    OverviewMotion,
    /// The overview's chrome fades in and out.
    OverviewFade,
}

impl AnimationEffect {
    pub const ALL: [Self; 20] = [
        Self::None,
        Self::GeometryEase,
        Self::GeometrySpring,
        Self::GeometrySnap,
        Self::WindowScale,
        Self::WindowGlide,
        Self::WindowPopin,
        Self::MinimizeLamp,
        Self::MinimizeSquash,
        Self::WorkspaceSlide,
        Self::SpecialDrop,
        Self::SpecialSwipe,
        Self::OverviewMotion,
        Self::OverviewFade,
        Self::WindowFade,
        Self::WindowSlide,
        Self::WindowUnfold,
        Self::WorkspaceSlideVertical,
        Self::WorkspaceCarry,
        Self::GeometryMorph,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::GeometryEase => "geometry.ease",
            Self::GeometrySpring => "geometry.spring",
            Self::GeometrySnap => "geometry.snap",
            Self::GeometryMorph => "geometry.morph",
            Self::WindowScale => "window.scale",
            Self::WindowGlide => "window.glide",
            Self::WindowPopin => "window.popin",
            Self::WindowFade => "window.fade",
            Self::WindowSlide => "window.slide",
            Self::WindowUnfold => "window.unfold",
            Self::MinimizeLamp => "minimize.lamp",
            Self::MinimizeSquash => "minimize.squash",
            Self::WorkspaceSlide => "workspace.slide",
            Self::WorkspaceSlideVertical => "workspace.slide.vertical",
            Self::WorkspaceCarry => "workspace.carry",
            Self::SpecialDrop => "special.drop",
            Self::SpecialSwipe => "special.swipe",
            Self::OverviewMotion => "overview.motion",
            Self::OverviewFade => "overview.fade",
        }
    }

    pub const fn is_available(self) -> bool {
        matches!(
            self,
            Self::None
                | Self::GeometryEase
                | Self::GeometrySpring
                | Self::GeometrySnap
                | Self::GeometryMorph
                | Self::WindowScale
                | Self::WindowGlide
                | Self::WindowPopin
                | Self::WindowFade
                | Self::WindowSlide
                | Self::WindowUnfold
                | Self::MinimizeLamp
                | Self::MinimizeSquash
                | Self::WorkspaceSlide
                | Self::WorkspaceSlideVertical
                | Self::WorkspaceCarry
                | Self::SpecialDrop
                | Self::SpecialSwipe
                | Self::OverviewMotion
                | Self::OverviewFade
        )
    }

    /// Returns whether this effect has an executor for the requested slot.
    ///
    /// `compatible_with` remains a separate semantic query: an effect can be
    /// conceptually compatible with a slot while its slot-specific executor is
    /// still planned.
    pub const fn is_available_for_slot(self, slot: AnimationSlot) -> bool {
        match self {
            Self::WorkspaceSlide | Self::WorkspaceSlideVertical => {
                matches!(slot, AnimationSlot::WorkspaceSwitch)
            }
            Self::WorkspaceCarry => matches!(slot, AnimationSlot::WorkspaceWindowMove),
            Self::GeometryMorph => matches!(
                slot,
                AnimationSlot::WindowResize | AnimationSlot::WindowMaximize
            ),
            Self::SpecialDrop | Self::SpecialSwipe => {
                matches!(slot, AnimationSlot::SpecialWorkspace)
            }
            Self::OverviewMotion | Self::OverviewFade => {
                matches!(slot, AnimationSlot::WorkspaceOverview)
            }
            Self::WindowScale
            | Self::WindowGlide
            | Self::WindowPopin
            | Self::WindowFade
            | Self::WindowSlide
            | Self::WindowUnfold => {
                matches!(slot, AnimationSlot::WindowOpen | AnimationSlot::WindowClose)
            }
            Self::MinimizeLamp | Self::MinimizeSquash => matches!(
                slot,
                AnimationSlot::WindowMinimize | AnimationSlot::WindowRestore
            ),
            _ => self.is_available(),
        }
    }

    pub const fn availability(self) -> &'static str {
        if self.is_available() {
            "available"
        } else {
            "planned"
        }
    }

    pub const fn availability_for_runtime(
        self,
        runtime_capabilities: super::AnimationRuntimeCapabilities,
    ) -> &'static str {
        match self {
            Self::MinimizeLamp if !runtime_capabilities.lamp_renderer => return "unavailable",
            Self::MinimizeSquash if !runtime_capabilities.squash_renderer => {
                return "unavailable";
            }
            _ => {}
        }
        if !self.is_available() {
            return "planned";
        }
        "available"
    }

    pub const fn is_executable(
        self,
        runtime_capabilities: super::AnimationRuntimeCapabilities,
    ) -> bool {
        self.is_available()
            && match self {
                Self::MinimizeLamp => runtime_capabilities.lamp_renderer,
                Self::MinimizeSquash => runtime_capabilities.squash_renderer,
                _ => true,
            }
    }

    pub const fn is_executable_for(
        self,
        slot: AnimationSlot,
        runtime_capabilities: super::AnimationRuntimeCapabilities,
    ) -> bool {
        self.is_available_for_slot(slot)
            && match self {
                Self::MinimizeLamp => runtime_capabilities.lamp_renderer,
                Self::MinimizeSquash => runtime_capabilities.squash_renderer,
                _ => true,
            }
    }

    pub fn parse(value: &str) -> Option<Self> {
        // Former ids named after other desktops; saved configurations that
        // use them keep working.
        let value = match value {
            "workspace.slide.hyprland" => "workspace.slide",
            "geometry.kde" => "geometry.ease",
            "geometry.macos" => "geometry.spring",
            "geometry.hyprland" => "geometry.snap",
            "special.slide" => "special.drop",
            "special.slide.hyprland" => "special.swipe",
            value => value,
        };
        Self::ALL.into_iter().find(|effect| effect.id() == value)
    }

    pub const fn compatible_with(self, slot: AnimationSlot) -> bool {
        match self {
            Self::None => true,
            Self::GeometryEase | Self::GeometrySpring | Self::GeometrySnap => {
                slot.geometry_kind().is_some()
            }
            Self::GeometryMorph => matches!(
                slot,
                AnimationSlot::WindowResize | AnimationSlot::WindowMaximize
            ),
            Self::WindowScale
            | Self::WindowGlide
            | Self::WindowPopin
            | Self::WindowFade
            | Self::WindowSlide
            | Self::WindowUnfold => {
                matches!(slot, AnimationSlot::WindowOpen | AnimationSlot::WindowClose)
            }
            Self::MinimizeLamp | Self::MinimizeSquash => {
                matches!(
                    slot,
                    AnimationSlot::WindowMinimize | AnimationSlot::WindowRestore
                )
            }
            Self::WorkspaceSlide | Self::WorkspaceSlideVertical => {
                matches!(slot, AnimationSlot::WorkspaceSwitch)
            }
            Self::WorkspaceCarry => matches!(slot, AnimationSlot::WorkspaceWindowMove),
            Self::SpecialDrop | Self::SpecialSwipe => {
                matches!(slot, AnimationSlot::SpecialWorkspace)
            }
            Self::OverviewMotion | Self::OverviewFade => {
                matches!(slot, AnimationSlot::WorkspaceOverview)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnimationPreset {
    Astrea,
    Classic,
    Fluid,
    /// Quick and lively: windows pop in from 80% and moves ease out
    /// exponentially (tuned to match the user's former Hyprland setup).
    Snappy,
}

impl AnimationPreset {
    pub const ALL: [Self; 4] = [Self::Astrea, Self::Classic, Self::Fluid, Self::Snappy];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Astrea => "astrea",
            Self::Classic => "classic",
            Self::Fluid => "fluid",
            Self::Snappy => "snappy",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        // Former ids named after other desktops; saved configurations that
        // use them keep working.
        let value = match value {
            "kde" => "classic",
            "macos" => "fluid",
            "hyprland" => "snappy",
            value => value,
        };
        Self::ALL.into_iter().find(|preset| preset.id() == value)
    }

    pub const fn requested_effect(self, slot: AnimationSlot) -> AnimationEffect {
        match (self, slot) {
            (
                Self::Astrea | Self::Classic,
                AnimationSlot::WindowOpen | AnimationSlot::WindowClose,
            ) => AnimationEffect::WindowScale,
            (Self::Fluid, AnimationSlot::WindowOpen | AnimationSlot::WindowClose) => {
                AnimationEffect::WindowGlide
            }
            (Self::Snappy, AnimationSlot::WindowOpen | AnimationSlot::WindowClose) => {
                AnimationEffect::WindowPopin
            }
            (_, AnimationSlot::WorkspaceSwitch) => AnimationEffect::WorkspaceSlide,
            (_, AnimationSlot::WorkspaceWindowMove) => AnimationEffect::WorkspaceCarry,
            (_, AnimationSlot::WorkspaceOverview) => AnimationEffect::OverviewMotion,
            (_, AnimationSlot::SpecialWorkspace) => AnimationEffect::SpecialSwipe,
            (
                Self::Astrea | Self::Classic,
                AnimationSlot::WindowMove
                | AnimationSlot::WindowResize
                | AnimationSlot::LayoutReflow
                | AnimationSlot::WindowMaximize
                | AnimationSlot::WindowFullscreen,
            ) => AnimationEffect::GeometryEase,
            (
                Self::Snappy,
                AnimationSlot::WindowMove
                | AnimationSlot::WindowResize
                | AnimationSlot::LayoutReflow
                | AnimationSlot::WindowMaximize
                | AnimationSlot::WindowFullscreen,
            ) => AnimationEffect::GeometrySnap,
            (
                Self::Astrea | Self::Snappy,
                AnimationSlot::WindowMinimize | AnimationSlot::WindowRestore,
            ) => AnimationEffect::MinimizeLamp,
            (Self::Classic, AnimationSlot::WindowMinimize | AnimationSlot::WindowRestore) => {
                AnimationEffect::MinimizeSquash
            }
            (
                Self::Fluid,
                AnimationSlot::WindowMove
                | AnimationSlot::WindowResize
                | AnimationSlot::LayoutReflow
                | AnimationSlot::WindowMaximize
                | AnimationSlot::WindowFullscreen,
            ) => AnimationEffect::GeometrySpring,
            _ => AnimationEffect::None,
        }
    }
}

pub const fn effect_for_request(
    slot: AnimationSlot,
    requested: AnimationEffect,
    enabled: bool,
    runtime_capabilities: super::AnimationRuntimeCapabilities,
) -> AnimationEffect {
    if enabled
        && requested.is_executable_for(slot, runtime_capabilities)
        && requested.compatible_with(slot)
    {
        requested
    } else {
        AnimationEffect::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_catalog_contains_all_v1_ids() {
        assert_eq!(AnimationSlot::ALL[0].id(), "window.move");
        assert_eq!(AnimationSlot::ALL[10].id(), "workspace.window-move");
        assert_eq!(AnimationEffect::ALL[7].id(), "minimize.lamp");
        assert_eq!(
            AnimationPreset::ALL.map(AnimationPreset::id),
            ["astrea", "classic", "fluid", "snappy"]
        );
    }

    #[test]
    fn former_desktop_named_ids_still_parse() {
        for (old, new) in [
            ("kde", AnimationPreset::Classic),
            ("macos", AnimationPreset::Fluid),
            ("hyprland", AnimationPreset::Snappy),
        ] {
            assert_eq!(AnimationPreset::parse(old), Some(new));
        }
        for (old, new) in [
            ("geometry.kde", AnimationEffect::GeometryEase),
            ("geometry.macos", AnimationEffect::GeometrySpring),
            ("geometry.hyprland", AnimationEffect::GeometrySnap),
            ("special.slide", AnimationEffect::SpecialDrop),
            ("special.slide.hyprland", AnimationEffect::SpecialSwipe),
        ] {
            assert_eq!(AnimationEffect::parse(old), Some(new));
        }
        for id in AnimationPreset::ALL
            .map(AnimationPreset::id)
            .into_iter()
            .chain(AnimationEffect::ALL.map(AnimationEffect::id))
        {
            for name in ["kde", "macos", "hyprland"] {
                assert!(!id.contains(name), "{id} still names another desktop");
            }
        }
    }

    #[test]
    fn workspace_slide_is_executable_only_for_workspace_switch() {
        let capabilities = super::super::AnimationRuntimeCapabilities::default();
        let effect = AnimationEffect::WorkspaceSlide;

        assert!(effect.is_available());
        assert!(effect.compatible_with(AnimationSlot::WorkspaceSwitch));
        assert!(effect.is_available_for_slot(AnimationSlot::WorkspaceSwitch));
        assert!(effect.is_executable_for(AnimationSlot::WorkspaceSwitch, capabilities));
        assert!(!effect.compatible_with(AnimationSlot::WorkspaceWindowMove));
        assert!(!effect.is_available_for_slot(AnimationSlot::WorkspaceWindowMove));
        assert!(!effect.is_executable_for(AnimationSlot::WorkspaceWindowMove, capabilities));
        let carry = AnimationEffect::WorkspaceCarry;
        assert!(carry.is_executable_for(AnimationSlot::WorkspaceWindowMove, capabilities));
        assert!(!carry.compatible_with(AnimationSlot::WorkspaceSwitch));
    }

    #[test]
    fn all_presets_use_the_same_workspace_effects() {
        for preset in AnimationPreset::ALL {
            assert_eq!(
                preset.requested_effect(AnimationSlot::WorkspaceSwitch),
                AnimationEffect::WorkspaceSlide
            );
            assert_eq!(
                preset.requested_effect(AnimationSlot::SpecialWorkspace),
                AnimationEffect::SpecialSwipe
            );
            assert_eq!(
                preset.requested_effect(AnimationSlot::WorkspaceWindowMove),
                AnimationEffect::WorkspaceCarry
            );
        }
    }

    #[test]
    fn special_slides_belong_only_to_the_special_workspace_slot() {
        let capabilities = super::super::AnimationRuntimeCapabilities::default();
        for effect in [AnimationEffect::SpecialDrop, AnimationEffect::SpecialSwipe] {
            assert!(effect.is_executable_for(AnimationSlot::SpecialWorkspace, capabilities));
            assert!(effect.compatible_with(AnimationSlot::SpecialWorkspace));
            assert!(!effect.compatible_with(AnimationSlot::WorkspaceSwitch));
        }
        assert!(!AnimationEffect::WorkspaceSlide.compatible_with(AnimationSlot::SpecialWorkspace));
        assert_eq!(
            AnimationEffect::parse("workspace.slide.hyprland"),
            Some(AnimationEffect::WorkspaceSlide)
        );
        assert_eq!(AnimationSlot::ALL[11].id(), "workspace.special");
    }

    #[test]
    fn astrea_resolves_lamp_for_minimize_and_restore() {
        let capabilities = super::super::AnimationRuntimeCapabilities {
            lamp_renderer: true,
            squash_renderer: false,
        };
        for slot in [AnimationSlot::WindowMinimize, AnimationSlot::WindowRestore] {
            let requested = AnimationPreset::Astrea.requested_effect(slot);
            assert_eq!(requested, AnimationEffect::MinimizeLamp);
            assert_eq!(
                effect_for_request(slot, requested, true, capabilities),
                AnimationEffect::MinimizeLamp
            );
        }
    }

    #[test]
    fn kde_resolves_squash_for_minimize_and_restore() {
        for slot in [AnimationSlot::WindowMinimize, AnimationSlot::WindowRestore] {
            assert_eq!(
                AnimationPreset::Classic.requested_effect(slot),
                AnimationEffect::MinimizeSquash
            );
        }
    }

    #[test]
    fn squash_is_unavailable_without_its_qualified_renderer() {
        let capabilities = super::super::AnimationRuntimeCapabilities {
            lamp_renderer: true,
            squash_renderer: false,
        };

        assert_eq!(
            AnimationEffect::MinimizeSquash.availability_for_runtime(capabilities),
            "unavailable"
        );
        assert!(
            !AnimationEffect::MinimizeSquash
                .is_executable_for(AnimationSlot::WindowMinimize, capabilities,)
        );
        assert!(
            AnimationEffect::MinimizeLamp
                .is_executable_for(AnimationSlot::WindowMinimize, capabilities,)
        );
    }

    #[test]
    fn squash_is_available_only_for_its_lifecycle_slots() {
        let capabilities = super::super::AnimationRuntimeCapabilities {
            lamp_renderer: false,
            squash_renderer: true,
        };

        assert_eq!(
            AnimationEffect::MinimizeSquash.availability_for_runtime(capabilities),
            "available"
        );
        assert!(
            AnimationEffect::MinimizeSquash
                .is_executable_for(AnimationSlot::WindowMinimize, capabilities,)
        );
        assert!(
            AnimationEffect::MinimizeSquash
                .is_executable_for(AnimationSlot::WindowRestore, capabilities,)
        );
        assert!(
            !AnimationEffect::MinimizeSquash
                .is_executable_for(AnimationSlot::WindowOpen, capabilities,)
        );
        assert!(
            !AnimationEffect::MinimizeLamp
                .is_executable_for(AnimationSlot::WindowMinimize, capabilities,)
        );
    }

    #[test]
    fn lamp_runtime_capability_controls_effective_resolution_without_changing_intent() {
        let requested = AnimationEffect::MinimizeLamp;
        let unavailable = super::super::AnimationRuntimeCapabilities::default();
        assert_eq!(
            effect_for_request(AnimationSlot::WindowMinimize, requested, true, unavailable),
            AnimationEffect::None
        );
        assert_eq!(
            requested.availability_for_runtime(unavailable),
            "unavailable"
        );
        assert_eq!(
            requested.availability_for_runtime(super::super::AnimationRuntimeCapabilities {
                lamp_renderer: true,
                squash_renderer: false,
            }),
            "available"
        );
    }

    #[test]
    fn geometry_presets_preserve_the_existing_families() {
        for slot in [
            AnimationSlot::WindowMove,
            AnimationSlot::WindowResize,
            AnimationSlot::LayoutReflow,
            AnimationSlot::WindowMaximize,
            AnimationSlot::WindowFullscreen,
        ] {
            assert_eq!(
                AnimationPreset::Astrea.requested_effect(slot),
                AnimationEffect::GeometryEase
            );
            assert_eq!(
                AnimationPreset::Classic.requested_effect(slot),
                AnimationEffect::GeometryEase
            );
            assert_eq!(
                AnimationPreset::Fluid.requested_effect(slot),
                AnimationEffect::GeometrySpring
            );
        }
    }

    #[test]
    fn available_and_incompatible_effects_are_validated_separately() {
        assert!(AnimationEffect::MinimizeLamp.is_available());
        assert!(!AnimationEffect::GeometryEase.compatible_with(AnimationSlot::WindowOpen));
    }

    #[test]
    fn window_effects_are_available_and_executable_for_open_and_close() {
        let capabilities = super::super::AnimationRuntimeCapabilities::default();
        for effect in [AnimationEffect::WindowScale, AnimationEffect::WindowGlide] {
            assert!(effect.compatible_with(AnimationSlot::WindowClose));
            assert!(effect.is_available());
            assert!(effect.is_available_for_slot(AnimationSlot::WindowOpen));
            assert!(effect.is_available_for_slot(AnimationSlot::WindowClose));
            assert!(effect.is_executable_for(AnimationSlot::WindowOpen, capabilities));
            assert!(effect.is_executable_for(AnimationSlot::WindowClose, capabilities));
            assert_eq!(
                effect_for_request(AnimationSlot::WindowOpen, effect, true, capabilities),
                effect
            );
            assert_eq!(
                effect_for_request(AnimationSlot::WindowClose, effect, true, capabilities),
                effect
            );
        }
    }

    #[test]
    fn open_and_close_presets_select_scale_or_glide() {
        assert_eq!(
            AnimationPreset::Astrea.requested_effect(AnimationSlot::WindowOpen),
            AnimationEffect::WindowScale
        );
        assert_eq!(
            AnimationPreset::Classic.requested_effect(AnimationSlot::WindowOpen),
            AnimationEffect::WindowScale
        );
        assert_eq!(
            AnimationPreset::Fluid.requested_effect(AnimationSlot::WindowOpen),
            AnimationEffect::WindowGlide
        );
        assert_eq!(
            AnimationPreset::Astrea.requested_effect(AnimationSlot::WindowClose),
            AnimationEffect::WindowScale
        );
        assert_eq!(
            AnimationPreset::Classic.requested_effect(AnimationSlot::WindowClose),
            AnimationEffect::WindowScale
        );
        assert_eq!(
            AnimationPreset::Fluid.requested_effect(AnimationSlot::WindowClose),
            AnimationEffect::WindowGlide
        );
    }

    #[test]
    fn disabling_animations_resolves_window_open_to_none() {
        assert_eq!(
            effect_for_request(
                AnimationSlot::WindowOpen,
                AnimationEffect::WindowScale,
                false,
                super::super::AnimationRuntimeCapabilities::default(),
            ),
            AnimationEffect::None
        );
    }
}
