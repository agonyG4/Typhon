use std::collections::BTreeSet;

use super::*;
use crate::compositor::{
    EffectAnchor, EffectAnchorScope, EffectSceneOrder, ResolvedEffectInstance, ResolvedEffectScene,
};
use crate::effects::*;

mod fixtures;
use fixtures::*;

mod compilation;
mod coverage;
mod dependencies;
mod fusion_reference;
mod incremental;
mod memo;
mod metadata;
mod optimizer;
mod pass_demand;
mod precomputed_backdrop;
mod regional_demand;
mod sampling;
mod terminal_fusion;
mod topology;
