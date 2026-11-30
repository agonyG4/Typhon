use super::*;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VisualGroupId(NonZeroU32);

impl VisualGroupId {
    pub const fn new(value: u32) -> Option<Self> {
        match NonZeroU32::new(value) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualStackGroup {
    pub(super) root_surface_id: u32,
    pub(super) root_surface_index: usize,
    pub(super) surface_indices: Arc<Vec<usize>>,
    pub(super) popup: bool,
}

impl VisualStackGroup {
    pub fn root_surface_id(&self) -> u32 {
        self.root_surface_id
    }

    pub fn root_surface_index(&self) -> usize {
        self.root_surface_index
    }

    pub fn surface_indices(&self) -> &[usize] {
        &self.surface_indices
    }

    pub fn is_popup(&self) -> bool {
        self.popup
    }

    pub fn id_for_order(index: usize) -> Option<VisualGroupId> {
        VisualGroupId::new(u32::try_from(index).ok()?.saturating_add(1))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowVisualGroup {
    pub(super) visual: VisualStackGroup,
    pub(super) decoration_index: Option<usize>,
}

impl WindowVisualGroup {
    pub fn root_surface_id(&self) -> u32 {
        self.visual.root_surface_id()
    }

    pub fn surface_indices(&self) -> &[usize] {
        self.visual.surface_indices()
    }

    pub fn decoration_index(&self) -> Option<usize> {
        self.decoration_index
    }

    pub fn is_popup_group(&self) -> bool {
        self.visual.is_popup()
    }
    pub fn orphan_decoration_count(
        surfaces: &[RenderableSurface],
        decorations: &[DecorationRenderInstance],
    ) -> u32 {
        let root_indices = surface_root_indices(surfaces);
        let mut orphan_decoration_count = 0u32;
        for decoration in decorations {
            let has_live_root = surfaces.iter().enumerate().any(|(index, surface)| {
                root_indices.get(index) == Some(&index)
                    && surface.surface_id == decoration.root_surface_id
            });
            if !has_live_root {
                orphan_decoration_count = orphan_decoration_count.saturating_add(1);
            }
        }
        orphan_decoration_count
    }

    pub fn stack_order_with_popups(
        surfaces: &[RenderableSurface],
        decorations: &[DecorationRenderInstance],
        popup_surface_ids: &[u32],
    ) -> Vec<Self> {
        window_visual_stack_order_with_popups(surfaces, decorations, popup_surface_ids)
    }
}

/// Return the shared back-to-front visual ownership groups used by rendering
/// and input. Ordinary client subsurfaces stay with their root window; popup
/// roots split into their own group so they remain above the parent SSD.
/// Group-index materialization is linear after root resolution. The existing
/// parent-chain walk resolves each surface independently, so a degenerate
/// deeply nested scene can still make that helper O(N²); this change does not
/// claim to remove that pre-existing ownership cost.
pub fn visual_stack_groups(
    surfaces: &[RenderableSurface],
    popup_surface_ids: &[u32],
) -> Vec<VisualStackGroup> {
    shared_visual_stack_groups(surfaces, popup_surface_ids)
        .as_ref()
        .clone()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct VisualTopologyKey {
    pub(super) surface: u32,
    pub(super) parent: Option<u32>,
    render_parent: Option<u32>,
}

impl VisualTopologyKey {
    pub(super) fn from_surface(surface: &RenderableSurface) -> Self {
        Self {
            surface: surface.surface_id,
            parent: surface.placement.parent_surface_id,
            render_parent: surface
                .render_placement
                .unwrap_or(surface.placement)
                .parent_surface_id,
        }
    }
}

pub(super) struct VisualTopologyEntry {
    keys: Vec<VisualTopologyKey>,
    popup_ids: Vec<u32>,
    pub(super) groups: Arc<Vec<VisualStackGroup>>,
}

thread_local! {
    static VISUAL_TOPOLOGY_MEMO: std::cell::RefCell<std::collections::VecDeque<VisualTopologyEntry>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

/// Topology depends only on ordering, parent links and popup membership.
/// Buffer swaps, damage, animation position and dimensions cannot invalidate it.
pub fn shared_visual_stack_groups(
    surfaces: &[RenderableSurface],
    popup_surface_ids: &[u32],
) -> Arc<Vec<VisualStackGroup>> {
    VISUAL_TOPOLOGY_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        let found = memo.iter().position(|entry| {
            entry.popup_ids == popup_surface_ids
                && entry.keys.len() == surfaces.len()
                && entry
                    .keys
                    .iter()
                    .copied()
                    .eq(surfaces.iter().map(VisualTopologyKey::from_surface))
        });
        if let Some(index) = found {
            if index != 0 {
                let entry = memo.remove(index).expect("matched topology");
                memo.push_front(entry);
            }
            return Arc::clone(&memo.front().expect("matched topology").groups);
        }
        let groups = Arc::new(build_visual_stack_groups(surfaces, popup_surface_ids));
        if memo.len() == 3 {
            memo.pop_back();
        }
        memo.push_front(VisualTopologyEntry {
            keys: surfaces
                .iter()
                .map(VisualTopologyKey::from_surface)
                .collect(),
            popup_ids: popup_surface_ids.to_vec(),
            groups: Arc::clone(&groups),
        });
        groups
    })
}

pub(super) fn build_visual_stack_groups(
    surfaces: &[RenderableSurface],
    popup_surface_ids: &[u32],
) -> Vec<VisualStackGroup> {
    let root_indices = surface_root_indices(surfaces);
    let popup_surface_ids = popup_surface_ids
        .iter()
        .copied()
        .collect::<rustc_hash::FxHashSet<_>>();
    let index_by_id = surfaces
        .iter()
        .enumerate()
        .map(|(index, surface)| (surface.surface_id, index))
        .collect::<rustc_hash::FxHashMap<_, _>>();
    let visual_roots = surfaces
        .iter()
        .enumerate()
        .map(|(index, _)| {
            visual_group_root_index(
                index,
                surfaces,
                &index_by_id,
                &root_indices,
                &popup_surface_ids,
            )
        })
        .collect::<Vec<_>>();
    // Roots are surface indices, so groups are gathered by index.
    let mut group_roots = Vec::new();
    let mut surface_indices_by_root = vec![Vec::new(); surfaces.len()];
    for (index, root_index) in visual_roots.iter().copied().enumerate() {
        if surface_indices_by_root[root_index].is_empty() {
            group_roots.push(root_index);
        }
        surface_indices_by_root[root_index].push(index);
    }
    group_roots
        .into_iter()
        .map(|root_index| VisualStackGroup {
            root_surface_id: surfaces[root_index].surface_id,
            root_surface_index: root_index,
            surface_indices: Arc::new(std::mem::take(&mut surface_indices_by_root[root_index])),
            popup: popup_surface_ids.contains(&surfaces[root_index].surface_id),
        })
        .collect()
}

/// Return the authoritative back-to-front normal-window visual order.
///
/// A group owns its root and every descendant surface, plus the optional SSD
/// for that root.  Renderers may choose a different command representation,
/// but they must consume this ownership order rather than appending all SSD
/// primitives after unrelated windows.
pub fn window_visual_stack_order(
    surfaces: &[RenderableSurface],
    decorations: &[DecorationRenderInstance],
) -> Vec<WindowVisualGroup> {
    window_visual_stack_order_with_popups(surfaces, decorations, &[])
}

/// Return visual ownership order while keeping XDG popups above their parent
/// window's server-side decoration. Ordinary client subsurfaces remain in
/// their normal window group.
pub(super) fn window_visual_stack_order_with_popups(
    surfaces: &[RenderableSurface],
    decorations: &[DecorationRenderInstance],
    popup_surface_ids: &[u32],
) -> Vec<WindowVisualGroup> {
    let decoration_indices = decorations
        .iter()
        .enumerate()
        .map(|(index, decoration)| (decoration.root_surface_id, index))
        .collect::<rustc_hash::FxHashMap<_, _>>();
    shared_visual_stack_groups(surfaces, popup_surface_ids)
        .iter()
        .cloned()
        .map(|visual| WindowVisualGroup {
            decoration_index: (!visual.is_popup())
                .then(|| decoration_indices.get(&visual.root_surface_id()).copied())
                .flatten(),
            visual,
        })
        .collect()
}

fn visual_group_root_index(
    index: usize,
    surfaces: &[RenderableSurface],
    index_by_id: &rustc_hash::FxHashMap<u32, usize>,
    root_indices: &[usize],
    popup_surface_ids: &rustc_hash::FxHashSet<u32>,
) -> usize {
    let mut current = index;
    // A parent chain longer than the surface count has a cycle.
    for _ in 0..=surfaces.len() {
        if popup_surface_ids.contains(&surfaces[current].surface_id) {
            return current;
        }
        let placement = surfaces[current]
            .render_placement
            .unwrap_or(surfaces[current].placement);
        let Some(parent_index) = placement
            .parent_surface_id
            .and_then(|parent_id| index_by_id.get(&parent_id).copied())
            .filter(|parent_index| *parent_index != current)
        else {
            break;
        };
        current = parent_index;
    }
    root_indices.get(index).copied().unwrap_or(index)
}
