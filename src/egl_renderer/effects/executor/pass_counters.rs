//! Cumulative counts of executed effect passes, by pass kind and by whether
//! the instance samples the shared below-windows backdrop. Read through
//! `astreactl effects retained`; a bench diffs two snapshots to get passes
//! per frame for a workload.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use oblivion_one::effects::{
    CompiledFrameGraph, EffectInstanceId, GraphTextureSource, RenderPassKind,
};

pub(crate) const PASS_KINDS: [(RenderPassKind, &str); 13] = [
    (RenderPassKind::SceneCapture, "scene_capture"),
    (RenderPassKind::SurfaceCapture, "surface_capture"),
    (RenderPassKind::NormalizeInput, "normalize_input"),
    (RenderPassKind::DualKawaseDownsample, "kawase_down"),
    (RenderPassKind::DualKawaseUpsample, "kawase_up"),
    (RenderPassKind::GaussianDownsample, "gaussian_down"),
    (RenderPassKind::GaussianHorizontal, "gaussian_h"),
    (RenderPassKind::GaussianVertical, "gaussian_v"),
    (RenderPassKind::Fragment, "fragment"),
    (RenderPassKind::Blend, "blend"),
    (RenderPassKind::Mask, "mask"),
    (RenderPassKind::Composite, "composite"),
    (RenderPassKind::OutputPostProcess, "output_post_process"),
];

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
/// `[own backdrop, shared backdrop][kind]`.
#[allow(clippy::declare_interior_mutable_const)]
const ROW: [AtomicU64; PASS_KINDS.len()] = [ZERO; PASS_KINDS.len()];
static PASSES: [[AtomicU64; PASS_KINDS.len()]; 2] = [ROW; 2];
/// Scene captures per effect instance id (background blurs carry the surface
/// id + 1 in the low bits).
static CAPTURES_BY_INSTANCE: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());
/// Retained candidate outcomes: hit, backdrop changed, no retained texture,
/// composite not executed, required input outside the valid region.
pub(crate) const RETAINED_OUTCOMES: [&str; 5] = [
    "hit",
    "backdrop_changed",
    "no_texture",
    "composite_skipped",
    "outside_valid",
];
static RETAINED: [AtomicU64; RETAINED_OUTCOMES.len()] = [ZERO; RETAINED_OUTCOMES.len()];

pub(crate) const STABILITY_MISS_GEOMETRY: u8 = 1;
pub(crate) const STABILITY_MISS_NO_DAMAGE: u8 = 2;
pub(crate) const STABILITY_MISS_DAMAGE_IN_SAMPLED: u8 = 4;
pub(crate) const STABILITY_MISS_TOPOLOGY: u8 = 8;
pub(crate) const STABILITY_MISS_BOUNDARY: u8 = 16;
pub(crate) const STABILITY_MISS_OWNER: u8 = 32;
pub(crate) const STABILITY_MISS_DEPENDENCY: u8 = 64;
pub(crate) const STABILITY_MISS_SEMANTIC: u8 = 128;
const STABILITY_MISS_NAMES: [&str; 8] = [
    "geometry_or_order",
    "no_scene_damage",
    "damage_in_sampled",
    "topology",
    "boundary",
    "capture_owner",
    "dependency",
    "semantic",
];
static STABILITY_MISSES: [AtomicU64; 8] = [ZERO; 8];

/// Reason counts per effect instance, so a bench can tell which instance a
/// miss belongs to.
static STABILITY_MISSES_BY_INSTANCE: std::sync::Mutex<Vec<(u64, [u64; 8])>> =
    std::sync::Mutex::new(Vec::new());

/// Counts each reason bit of a candidate whose backdrop is not proven
/// unchanged.
pub(crate) fn record_stability_miss(instance: EffectInstanceId, reasons: u8) {
    for (bit, counter) in STABILITY_MISSES.iter().enumerate() {
        if reasons & (1 << bit) != 0 {
            counter.fetch_add(1, Relaxed);
        }
    }
    let Ok(mut by_instance) = STABILITY_MISSES_BY_INSTANCE.lock() else {
        return;
    };
    let index = match by_instance.iter().position(|(id, _)| *id == instance.get()) {
        Some(index) => index,
        None if by_instance.len() < 64 => {
            by_instance.push((instance.get(), [0; 8]));
            by_instance.len() - 1
        }
        None => return,
    };
    for (bit, count) in by_instance[index].1.iter_mut().enumerate() {
        if reasons & (1 << bit) != 0 {
            *count += 1;
        }
    }
}

static RETAINED_BACKDROP_DAMAGE: AtomicU64 = AtomicU64::new(0);

/// A retained output kept with the pixels a backdrop content change reached
/// removed, instead of being dropped.
pub(crate) fn record_retained_backdrop_damage() {
    RETAINED_BACKDROP_DAMAGE.fetch_add(1, Relaxed);
}

pub(crate) fn record_retained_outcome(index: usize) {
    RETAINED[index].fetch_add(1, Relaxed);
}

/// The last planned effect scene: whether it had a shared backdrop point and
/// each instance's requested and validated backdrop reuse and bounds.
static LAST_SCENE: std::sync::Mutex<(bool, Vec<String>)> =
    std::sync::Mutex::new((false, Vec::new()));

static SCENE_SAMPLES: AtomicU64 = AtomicU64::new(0);

/// The scene and demotion snapshots are formatted on one planned frame in
/// 128, so the diagnostics stay off the per-frame path.
pub(crate) fn sample_effect_scene() -> bool {
    SCENE_SAMPLES.fetch_add(1, Relaxed) % 128 == 0
}

static DEMOTION_SAMPLES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn sample_demotion() -> bool {
    DEMOTION_SAMPLES.fetch_add(1, Relaxed) % 128 == 0
}

static DEMOTIONS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn record_demotion(text: String) {
    if let Ok(mut demotions) = DEMOTIONS.lock() {
        if let Some(index) = demotions
            .iter()
            .position(|known| known.split(' ').next() == text.split(' ').next())
        {
            demotions[index] = text;
        } else if demotions.len() < 16 {
            demotions.push(text);
        }
    }
}

pub(crate) fn record_effect_scene(shared_point: bool, instances: Vec<String>) {
    if let Ok(mut last) = LAST_SCENE.lock() {
        *last = (shared_point, instances);
    }
}

static GRAPH_EXECUTIONS: AtomicU64 = AtomicU64::new(0);
static SHARED_BUILDS: AtomicU64 = AtomicU64::new(0);
static SHARED_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static SHARED_FALLBACKS: AtomicU64 = AtomicU64::new(0);

fn kind_index(kind: RenderPassKind) -> usize {
    PASS_KINDS
        .iter()
        .position(|(candidate, _)| *candidate == kind)
        .expect("every pass kind is counted")
}

/// Instances of `graph` that sample the shared backdrop.
pub(crate) fn shared_backdrop_instances(graph: &CompiledFrameGraph) -> Vec<EffectInstanceId> {
    let mut instances = Vec::new();
    for pass in &graph.passes {
        let shared = pass.inputs.iter().any(|input| {
            graph.textures.iter().any(|texture| {
                texture.id == *input && texture.source == GraphTextureSource::PrecomputedBackdrop
            })
        });
        if shared && !instances.contains(&pass.instance) {
            instances.push(pass.instance);
        }
    }
    instances
}

pub(crate) fn record_graph_execution() {
    GRAPH_EXECUTIONS.fetch_add(1, Relaxed);
}

pub(crate) fn record_pass(kind: RenderPassKind, instance: EffectInstanceId, shared_backdrop: bool) {
    if kind == RenderPassKind::SceneCapture
        && let Ok(mut captures) = CAPTURES_BY_INSTANCE.lock()
    {
        if let Some(entry) = captures.iter_mut().find(|(id, _)| *id == instance.get()) {
            entry.1 += 1;
        } else if captures.len() < 64 {
            captures.push((instance.get(), 1));
        }
    }
    PASSES[usize::from(shared_backdrop)][kind_index(kind)].fetch_add(1, Relaxed);
}

/// A frame that prepared the shared backdrop: built, reused, or fell back.
pub(crate) fn record_shared_backdrop(built: bool, cache_hit: bool, fallback: bool) {
    if built {
        SHARED_BUILDS.fetch_add(1, Relaxed);
    }
    if cache_hit {
        SHARED_CACHE_HITS.fetch_add(1, Relaxed);
    }
    if fallback {
        SHARED_FALLBACKS.fetch_add(1, Relaxed);
    }
}

/// The counters as a JSON object for the control response.
pub(crate) fn effect_pass_counters_json() -> serde_json::Value {
    let passes = |row: usize| {
        PASS_KINDS
            .iter()
            .enumerate()
            .map(|(index, (_, name))| ((*name).to_owned(), PASSES[row][index].load(Relaxed).into()))
            .collect::<serde_json::Map<_, _>>()
    };
    serde_json::json!({
        "graphExecutions": GRAPH_EXECUTIONS.load(Relaxed),
        "ownBackdropPasses": passes(0),
        "sharedBackdropPasses": passes(1),
        "sharedBackdropBuilds": SHARED_BUILDS.load(Relaxed),
        "sharedBackdropCacheHits": SHARED_CACHE_HITS.load(Relaxed),
        "sharedBackdropFallbacks": SHARED_FALLBACKS.load(Relaxed),
        "capturesByInstance": CAPTURES_BY_INSTANCE
            .lock()
            .map(|captures| {
                captures
                    .iter()
                    .map(|(id, count)| (format!("{id:#x}"), serde_json::Value::from(*count)))
                    .collect::<serde_json::Map<_, _>>()
            })
            .unwrap_or_default(),
        "lastScene": LAST_SCENE.lock().map(|last| serde_json::json!({
            "sharedPoint": last.0,
            "instances": last.1,
            "demotions": DEMOTIONS.lock().map(|d| d.clone()).unwrap_or_default(),
        })).unwrap_or_default(),
        "retainedBackdropDamage": RETAINED_BACKDROP_DAMAGE.load(Relaxed),
        "stabilityMissesByInstance": STABILITY_MISSES_BY_INSTANCE
            .lock()
            .map(|by_instance| {
                by_instance
                    .iter()
                    .map(|(id, counts)| {
                        (
                            format!("{id:#x}"),
                            STABILITY_MISS_NAMES
                                .iter()
                                .zip(counts)
                                .filter(|(_, count)| **count != 0)
                                .map(|(name, count)| ((*name).to_owned(), (*count).into()))
                                .collect::<serde_json::Map<_, _>>()
                                .into(),
                        )
                    })
                    .collect::<serde_json::Map<_, _>>()
            })
            .unwrap_or_default(),
        "stabilityMisses": STABILITY_MISS_NAMES
            .iter()
            .zip(&STABILITY_MISSES)
            .map(|(name, count)| ((*name).to_owned(), count.load(Relaxed).into()))
            .collect::<serde_json::Map<_, _>>(),
        "retained": RETAINED_OUTCOMES
            .iter()
            .zip(&RETAINED)
            .map(|(name, count)| ((*name).to_owned(), count.load(Relaxed).into()))
            .collect::<serde_json::Map<_, _>>(),
    })
}
