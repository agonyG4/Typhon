use super::*;
use std::fmt::Write as _;

impl CompiledFrameGraph {
    /// Returns a bounded, deterministic description suitable for diagnostics.
    /// It names logical stages and allocation geometry but never includes shader
    /// source or user-provided uniform values.
    pub fn explain(&self) -> String {
        let capture_pixels = self
            .textures
            .iter()
            .filter(|texture| {
                matches!(
                    texture.source,
                    GraphTextureSource::CapturedScene | GraphTextureSource::CapturedTarget
                )
            })
            .map(|texture| u64::from(texture.width).saturating_mul(u64::from(texture.height)))
            .sum::<u64>();
        let output_pixels = region_pixels(&self.final_damage);
        let mut explanation = format!(
            "effects graph: instances={} passes={} textures={} peak_live={} capture_px={} output_px={}\n",
            self.stats.effect_instances,
            self.stats.passes,
            self.stats.textures,
            self.stats.peak_live_intermediates,
            capture_pixels,
            output_pixels,
        );
        for (index, pass) in self.passes.iter().enumerate() {
            let _ = write!(
                explanation,
                "  #{index} {} instance={} anchor={} ",
                pass_label(pass),
                pass.instance.get(),
                anchor_label(pass.anchor),
            );
            if let Some(input) = pass.inputs.first() {
                let _ = write!(explanation, "input=t{} ", input.get());
            }
            if pass.inputs.len() > 1 {
                let _ = write!(explanation, "inputs={} ", pass.inputs.len());
            }
            if let Some(output) = pass.output {
                let _ = write!(explanation, "output=t{} ", output.get());
                if let Some(texture) = self.textures.iter().find(|texture| texture.id == output) {
                    let _ = write!(explanation, "size={}x{} ", texture.width, texture.height);
                }
            }
            if let Some(radius) = pass.blur_radius {
                let _ = write!(explanation, "radius={radius} ");
            }
            explanation.push('\n');
        }
        explanation
    }
}

fn pass_label(pass: &CompiledRenderPass) -> &'static str {
    match pass.kind {
        RenderPassKind::SceneCapture => "capture_scene",
        RenderPassKind::SurfaceCapture => "capture_target",
        RenderPassKind::NormalizeInput => "normalize_input",
        RenderPassKind::DualKawaseDownsample => "kawase_down",
        RenderPassKind::DualKawaseUpsample => "kawase_up",
        RenderPassKind::GaussianDownsample => "gaussian_down",
        RenderPassKind::GaussianHorizontal => "gaussian_h",
        RenderPassKind::GaussianVertical => "gaussian_v",
        RenderPassKind::Fragment => pass.stage.as_ref().map_or("fragment", node_label),
        RenderPassKind::Blend => "blend",
        RenderPassKind::Mask => "mask",
        RenderPassKind::Composite => "composite",
        RenderPassKind::OutputPostProcess => "output_post_process",
    }
}

fn node_label(node: &EffectNodeKind) -> &'static str {
    match node {
        EffectNodeKind::Source(_) => "source",
        EffectNodeKind::DualKawaseBlur(_) => "kawase",
        EffectNodeKind::GaussianBlur(_) => "gaussian",
        EffectNodeKind::ColorMatrix(_) => "color_matrix",
        EffectNodeKind::Tint(_) => "tint",
        EffectNodeKind::Noise(_) => "noise",
        EffectNodeKind::CustomFragment(_) => "custom",
        EffectNodeKind::Blend(_) => "blend",
        EffectNodeKind::Mask(_) => "mask",
    }
}

fn anchor_label(anchor: EffectAnchor) -> String {
    match anchor {
        EffectAnchor::BeforeSurface(id) => format!("before_surface={id}"),
        EffectAnchor::ReplaceSurface(id) => format!("replace_surface={id}"),
        EffectAnchor::AfterSurface(id) => format!("after_surface={id}"),
        EffectAnchor::OutputPostProcess => "output_post_process".to_owned(),
    }
}

pub(super) fn region_pixels(region: &EffectRegion) -> u64 {
    region.rects().iter().fold(0u64, |total, rect| {
        total.saturating_add(u64::from(rect.width).saturating_mul(u64::from(rect.height)))
    })
}
