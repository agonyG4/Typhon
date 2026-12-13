use std::collections::HashMap;

use khronos_egl as egl;
use oblivion_one::compositor::{RenderableSurface, SurfaceCommitCounter, SurfaceResourceSyncState};
use oblivion_one::render_backend::buffer::DmabufImageKey;

use super::super::{EglInstance, RendererResult, SurfaceConsumerPlan, native_egl_debug_enabled};
use super::dmabuf_import::{
    DmabufImportDiagnosticContext, DmabufImportPath, DmabufImportRegistryState,
    log_dmabuf_import_context,
};
use super::image::{
    EglImageResource, create_uploaded_argb_resource, destroy_image_resource,
    write_surface_pixels_to_resource,
};
use super::upload::UploadScratch;
use super::{RendererResourceState, ResourceTelemetry};

pub(in crate::egl_renderer) struct SurfaceResourceInputs<'a> {
    pub(in crate::egl_renderer) canonical: &'a [RenderableSurface],
    pub(in crate::egl_renderer) lifecycle: &'a [RenderableSurface],
    pub(in crate::egl_renderer) client_cursor: Option<&'a RenderableSurface>,
}

pub(super) struct SurfaceResourceStore {
    pub(super) resources: HashMap<u32, EglSurfaceResource>,
    active_surface_ids: Vec<u32>,
    cold_since: HashMap<u32, std::time::Instant>,
    last_cold_sweep: Option<std::time::Instant>,
}

impl Default for SurfaceResourceStore {
    fn default() -> Self {
        Self {
            resources: HashMap::new(),
            active_surface_ids: Vec::new(),
            cold_since: HashMap::new(),
            last_cold_sweep: None,
        }
    }
}

impl SurfaceResourceStore {
    pub(super) fn destroy_all(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
    ) {
        for (_, resource) in self.resources.drain() {
            destroy_surface_resource(gl, egl, egl_display, resource);
        }
        self.cold_since.clear();
        self.last_cold_sweep = None;
    }
}

pub(super) enum EglSurfaceResource {
    Uploaded {
        image: EglImageResource,
        shm_synced_commit: Option<SurfaceCommitCounter>,
    },
    Dmabuf {
        key: DmabufImageKey,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ActiveDmabufResourceSummary {
    pub(super) active_surface_binding_count: usize,
    pub(super) active_keys: std::collections::HashSet<DmabufImageKey>,
}

pub(super) fn summarize_active_dmabuf_resources(
    resources: &HashMap<u32, EglSurfaceResource>,
) -> ActiveDmabufResourceSummary {
    let mut summary = ActiveDmabufResourceSummary::default();
    for resource in resources.values() {
        let EglSurfaceResource::Dmabuf { key } = resource else {
            continue;
        };
        summary.active_surface_binding_count =
            summary.active_surface_binding_count.saturating_add(1);
        summary.active_keys.insert(key.clone());
    }
    summary
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SurfaceResourceLifetimeAction {
    Keep,
    DetachDmabuf,
    Destroy,
}

impl EglSurfaceResource {
    pub(super) fn advance_shm_sync_baseline(&mut self, synced_commit: SurfaceCommitCounter) {
        if let Self::Uploaded {
            shm_synced_commit, ..
        } = self
        {
            *shm_synced_commit = Some(synced_commit);
        }
    }

    pub(super) fn update_for(
        &self,
        surface: &RenderableSurface,
        sync_state: SurfaceResourceSyncState,
    ) -> EglSurfaceResourceUpdate {
        match self {
            Self::Uploaded {
                image,
                shm_synced_commit,
            } => {
                let buffer_size = surface.buffer_size();
                if image.size != (buffer_size.width, buffer_size.height) {
                    return EglSurfaceResourceUpdate::Recreate;
                }
                if surface.cpu_pixels().is_none() {
                    return if surface.dmabuf_handle().is_some() {
                        EglSurfaceResourceUpdate::Recreate
                    } else {
                        EglSurfaceResourceUpdate::UnsupportedBuffer
                    };
                }
                if image.egl_image.is_some() {
                    return EglSurfaceResourceUpdate::Recreate;
                }
                if !sync_state.authoritative {
                    return EglSurfaceResourceUpdate::FullShmResync;
                }
                if *shm_synced_commit == Some(sync_state.current_commit) {
                    return EglSurfaceResourceUpdate::Reuse;
                }
                if surface.damage.is_history_lost() {
                    return EglSurfaceResourceUpdate::FullShmResync;
                }
                if sync_state.complete_since.is_some_and(|complete_since| {
                    shm_synced_commit.is_some_and(|synced| synced >= complete_since)
                }) {
                    return if surface.damage.is_empty() {
                        EglSurfaceResourceUpdate::ReuseShm
                    } else {
                        EglSurfaceResourceUpdate::UploadDamage
                    };
                }
                EglSurfaceResourceUpdate::FullShmResync
            }
            Self::Dmabuf { key } => {
                if surface.cpu_pixels().is_some() {
                    return EglSurfaceResourceUpdate::Recreate;
                }
                if surface
                    .dmabuf_handle()
                    .map(|handle| DmabufImageKey::from_handle(surface.buffer_id(), handle))
                    .is_some_and(|current_key| &current_key == key)
                {
                    EglSurfaceResourceUpdate::ReuseDmabuf
                } else if surface.dmabuf_handle().is_some() {
                    EglSurfaceResourceUpdate::Recreate
                } else {
                    EglSurfaceResourceUpdate::UnsupportedBuffer
                }
            }
        }
    }

    fn write_shm_damage(
        &mut self,
        gl: &glow::Context,
        surface: &RenderableSurface,
        force_full_upload: bool,
        synced_commit: SurfaceCommitCounter,
        upload: &mut UploadScratch,
    ) -> usize {
        let Self::Uploaded {
            image,
            shm_synced_commit,
        } = self
        else {
            unreachable!("only uploaded surface resources can receive SHM damage")
        };
        let upload_bytes =
            write_surface_pixels_to_resource(gl, image, surface, force_full_upload, upload);
        image.generation = surface.generation;
        *shm_synced_commit = Some(synced_commit);
        upload_bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EglSurfaceResourceUpdate {
    Reuse,
    ReuseShm,
    ReuseDmabuf,
    UploadDamage,
    FullShmResync,
    Recreate,
    UnsupportedBuffer,
}

pub(super) fn classify_surface_resource_lifetime(
    resource: &EglSurfaceResource,
    surface: &RenderableSurface,
) -> SurfaceResourceLifetimeAction {
    match resource {
        EglSurfaceResource::Dmabuf { key } => {
            let current_key = surface
                .dmabuf_handle()
                .map(|handle| DmabufImageKey::from_handle(surface.buffer_id(), handle));
            if current_key.as_ref() == Some(key) {
                SurfaceResourceLifetimeAction::Keep
            } else {
                SurfaceResourceLifetimeAction::DetachDmabuf
            }
        }
        EglSurfaceResource::Uploaded { image, .. } => {
            let size = surface.buffer_size();
            if surface.cpu_pixels().is_some() && image.size == (size.width, size.height) {
                SurfaceResourceLifetimeAction::Keep
            } else {
                SurfaceResourceLifetimeAction::Destroy
            }
        }
    }
}

pub(super) fn reconcile_surface_resource_backing(
    surface_resources: &mut HashMap<u32, EglSurfaceResource>,
    surface: &RenderableSurface,
) -> Option<(SurfaceResourceLifetimeAction, EglSurfaceResource)> {
    let action = surface_resources
        .get(&surface.surface_id)
        .map(|resource| classify_surface_resource_lifetime(resource, surface))?;
    if action == SurfaceResourceLifetimeAction::Keep {
        return None;
    }
    surface_resources
        .remove(&surface.surface_id)
        .map(|resource| (action, resource))
}

fn uploaded_texture_bytes(resource: &EglSurfaceResource) -> u64 {
    match resource {
        EglSurfaceResource::Uploaded { image, .. } => u64::from(image.size.0)
            .saturating_mul(u64::from(image.size.1))
            .saturating_mul(4),
        EglSurfaceResource::Dmabuf { .. } => 0,
    }
}

fn destroy_surface_resource(
    gl: &glow::Context,
    egl: &EglInstance,
    egl_display: egl::Display,
    resource: EglSurfaceResource,
) {
    if let EglSurfaceResource::Uploaded { image, .. } = resource {
        destroy_image_resource(gl, egl, egl_display, image);
    }
}

impl RendererResourceState {
    #[cfg(feature = "wallpaper-runtime")]
    pub(in crate::egl_renderer) fn wallpaper_replaces_shm(
        &self,
        surface: &RenderableSurface,
    ) -> bool {
        ((self.wallpaper_texture.is_some() && self.wallpaper_surface == Some(surface.surface_id))
            || (self.static_texture().is_some() && self.static_surface == Some(surface.surface_id)))
            && surface.cpu_pixels().is_some()
            && surface.buffer.rgb_transfer().is_identity()
    }

    /// Run an infrequent pressure check, not a full-scene scan per repaint.
    /// The budget applies only to recreatable uploaded textures, never client
    /// DMA-BUF backing, release obligations, or lifecycle snapshots.
    pub(in crate::egl_renderer) fn cold_surface_sweep_budget(&mut self) -> Option<u64> {
        static BUDGET: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let budget = *BUDGET.get_or_init(|| {
            std::env::var("TYPHON_COLD_SHM_BUDGET_MIB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(128)
                .saturating_mul(1024 * 1024)
        });
        if budget == 0 {
            return None;
        }
        let now = std::time::Instant::now();
        if self
            .surfaces
            .last_cold_sweep
            .is_some_and(|last| now.duration_since(last) < std::time::Duration::from_secs(1))
        {
            return None;
        }
        self.surfaces.last_cold_sweep = Some(now);
        let bytes = self
            .surfaces
            .resources
            .values()
            .map(uploaded_texture_bytes)
            .fold(0u64, u64::saturating_add);
        if bytes <= budget {
            self.surfaces.cold_since.clear();
            return None;
        }
        Some(budget)
    }

    pub(in crate::egl_renderer) fn evict_cold_uploaded_surfaces(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        budget: u64,
        visible: &SurfaceConsumerPlan,
        demanded: &SurfaceConsumerPlan,
        canonical: &[RenderableSurface],
    ) {
        let now = std::time::Instant::now();
        let mut total = 0u64;
        let mut cold = Vec::new();
        self.surfaces
            .cold_since
            .retain(|id, _| self.surfaces.resources.contains_key(id));
        for (&id, resource) in &self.surfaces.resources {
            let bytes = uploaded_texture_bytes(resource);
            total = total.saturating_add(bytes);
            if bytes == 0
                || visible.surface_ids().binary_search(&id).is_ok()
                || demanded.surface_ids().binary_search(&id).is_ok()
                || !canonical
                    .iter()
                    .any(|surface| surface.surface_id == id && surface.cpu_pixels().is_some())
            {
                self.surfaces.cold_since.remove(&id);
                continue;
            }
            let since = *self.surfaces.cold_since.entry(id).or_insert(now);
            if now.duration_since(since) >= std::time::Duration::from_secs(15) {
                cold.push((since, id, bytes));
            }
        }
        cold.sort_unstable();
        for (_, id, bytes) in cold {
            if total <= budget {
                break;
            }
            if let Some(resource) = self.surfaces.resources.remove(&id) {
                destroy_surface_resource(gl, egl, egl_display, resource);
                self.surfaces.cold_since.remove(&id);
                total = total.saturating_sub(bytes);
            }
        }
    }

    pub(in crate::egl_renderer) fn sweep_warm_dmabuf_views(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        telemetry: &mut ResourceTelemetry<'_>,
    ) {
        if self.dmabuf.warm_sweep_due() {
            let summary = summarize_active_dmabuf_resources(&self.surfaces.resources);
            if self
                .dmabuf
                .evict_warm_views(gl, egl, egl_display, &summary.active_keys)
            {
                self.dmabuf.publish_metrics(
                    summary.active_surface_binding_count,
                    &summary.active_keys,
                    telemetry,
                );
            }
        }
    }

    pub(super) fn publish_current_dmabuf_owner_metrics(
        &mut self,
        telemetry: &mut ResourceTelemetry<'_>,
    ) {
        let summary = summarize_active_dmabuf_resources(&self.surfaces.resources);
        self.dmabuf.publish_metrics(
            summary.active_surface_binding_count,
            &summary.active_keys,
            telemetry,
        );
    }

    pub(in crate::egl_renderer) fn reconcile_surface_resource_lifetimes(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        surfaces: &[RenderableSurface],
        lifecycle_surfaces: &[RenderableSurface],
        client_cursor: Option<&RenderableSurface>,
        telemetry: &mut ResourceTelemetry<'_>,
    ) -> RendererResult<()> {
        if let Some(store) = self.rgb_color.as_mut() {
            store.retain(gl, surfaces.iter().chain(lifecycle_surfaces).chain(client_cursor));
        }
        self.dmabuf.evict_dead(gl, egl, egl_display, telemetry);
        #[cfg(feature = "vulkan-yuv")]
        if let Some(bridge) = self.yuv_vulkan.as_mut() {
            bridge.retire_stale(
                gl,
                egl,
                egl_display,
                surfaces,
                lifecycle_surfaces,
                client_cursor,
            )?;
        }
        self.surfaces.active_surface_ids.clear();
        self.surfaces
            .active_surface_ids
            .extend(surfaces.iter().map(|surface| surface.surface_id));
        self.surfaces
            .active_surface_ids
            .extend(lifecycle_surfaces.iter().map(|surface| surface.surface_id));
        self.surfaces
            .active_surface_ids
            .extend(client_cursor.map(|surface| surface.surface_id));
        self.surfaces.active_surface_ids.sort_unstable();
        self.surfaces.active_surface_ids.dedup();

        for surface in surfaces
            .iter()
            .chain(lifecycle_surfaces)
            .chain(client_cursor)
        {
            #[cfg(feature = "wallpaper-runtime")]
            if self.wallpaper_replaces_shm(surface) {
                if let Some(resource) = self.surfaces.resources.remove(&surface.surface_id) {
                    destroy_surface_resource(gl, egl, egl_display, resource);
                }
                continue;
            }
            let Some((action, resource)) =
                reconcile_surface_resource_backing(&mut self.surfaces.resources, surface)
            else {
                continue;
            };
            match action {
                SurfaceResourceLifetimeAction::DetachDmabuf => {}
                SurfaceResourceLifetimeAction::Destroy => {
                    destroy_surface_resource(gl, egl, egl_display, resource);
                }
                SurfaceResourceLifetimeAction::Keep => {
                    unreachable!("current surface resource reconciliation never removes Keep")
                }
            }
        }

        let mut stale_ids = Vec::new();
        for &surface_id in self.surfaces.resources.keys() {
            if self
                .surfaces
                .active_surface_ids
                .binary_search(&surface_id)
                .is_err()
            {
                stale_ids.push(surface_id);
            }
        }
        for surface_id in stale_ids {
            if let Some(resource) = self.surfaces.resources.remove(&surface_id) {
                destroy_surface_resource(gl, egl, egl_display, resource);
            }
            self.dmabuf.failed_surface_generations.remove(&surface_id);
        }

        if !self.dmabuf.failed_surface_generations.is_empty() {
            self.dmabuf
                .failed_surface_generations
                .retain(|id, _| self.surfaces.active_surface_ids.binary_search(id).is_ok());
        }
        self.publish_current_dmabuf_owner_metrics(telemetry);
        Ok(())
    }

    pub(in crate::egl_renderer) fn realize_surface_resources_for_consumers(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        inputs: SurfaceResourceInputs<'_>,
        consumers: &SurfaceConsumerPlan,
        _allow_external_yuv: impl Fn() -> bool,
        sync_states: &[SurfaceResourceSyncState],
        telemetry: &mut ResourceTelemetry<'_>,
    ) -> RendererResult<()> {
        // Validate before mutation or wallpaper/YUV shortcuts. A draw-layer
        // ID cannot select two different committed content snapshots.
        let all = inputs.canonical.iter().chain(inputs.lifecycle).chain(inputs.client_cursor);
        for surface in all.clone().filter(|s| !s.buffer.rgb_transfer().is_identity()
            && consumers.surface_ids().binary_search(&s.surface_id).is_ok()) {
            let admitted = match surface.dmabuf_handle() {
                Some(_) => self.rgb_color.as_ref().is_some_and(|store| store.admits_dmabuf(egl, egl_display, surface, None)),
                None => surface.buffer.supports_rgb_transfer(surface.buffer.rgb_transfer()),
            };
            let conflicting = all.clone().any(|other| other.surface_id == surface.surface_id
                && !super::rgb_color::same_rgb_snapshot(surface, other));
            if !admitted || conflicting || surface.buffer.yuv_conversion().is_some()
                || inputs.client_cursor.is_some_and(|cursor| cursor.surface_id == surface.surface_id) {
                if let Some(store) = self.rgb_color.as_mut() { store.invalidate(surface.surface_id); }
                return Err(std::io::Error::other("RGB color resource outside admitted surface contract").into());
            }
        }
        #[cfg(feature = "vulkan-yuv")]
        let external_allowed = std::cell::OnceCell::new();
        for surface in inputs
            .canonical
            .iter()
            .chain(inputs.lifecycle)
            .chain(inputs.client_cursor)
        {
            if consumers
                .surface_ids()
                .binary_search(&surface.surface_id)
                .is_err()
            {
                continue;
            }
            if surface.buffer.rgb_transfer().is_identity() {
                if let Some(store)=self.rgb_color.as_mut(){store.remove(gl,surface.surface_id);}
            }
            if !self.surfaces.cold_since.is_empty() {
                self.surfaces.cold_since.remove(&surface.surface_id);
            }
            #[cfg(feature = "wallpaper-runtime")]
            if self.wallpaper_replaces_shm(surface) {
                continue;
            }
            let sync_state = sync_states
                .iter()
                .find(|state| state.surface_id == surface.surface_id)
                .copied()
                .unwrap_or(SurfaceResourceSyncState {
                    surface_id: surface.surface_id,
                    complete_since: None,
                    current_commit: SurfaceCommitCounter::default(),
                    authoritative: false,
                });
            #[cfg(feature = "vulkan-yuv")]
            if surface.buffer.yuv_conversion().is_some()
                && !self.yuv_external_unavailable
                && super::yuv_external::enabled()
                && super::yuv_vulkan::experimental_enabled()
                // Qualification covers native-size sampling, not fractional
                // scale, crop or transformed video planes.
                && surface.buffer_scale == 1
                && surface.buffer_transform == wayland_server::protocol::wl_output::Transform::Normal
                && surface.viewport_source.is_none()
                && surface.viewport_destination.is_none()
                && surface.render_target_size.is_none()
                && surface.content_uv_extent.is_none()
                && surface.render_placement.is_none_or(|p|p==surface.placement)
                && (surface.width,surface.height)==(surface.buffer_size().width,surface.buffer_size().height)
                && surface.buffer.yuv_conversion().zip(surface.dmabuf_handle())
                    .is_some_and(|(c,h)|super::yuv_external::qualified_metadata(c,h))
                && inputs.client_cursor.is_none_or(|cursor|cursor.surface_id!=surface.surface_id)
                && *external_allowed.get_or_init(&_allow_external_yuv)
            {
                if self.yuv_external.is_none() {
                    match super::yuv_external::ExternalYuvStore::new(gl, egl, egl_display) {
                        Ok(store) => self.yuv_external = Some(Box::new(store)),
                        Err(error) => {
                            self.yuv_external_unavailable = true;
                            eprintln!("Typhon direct YUV unavailable: {error}");
                        }
                    }
                }
                if let Some(store) = self.yuv_external.as_mut() {
                    let previous_context = egl.get_current_context();
                    match store.prepare(gl, egl, egl_display, surface) {
                        Ok(true) => {
                            if let Some(bridge) = self.yuv_vulkan.as_mut() {
                                bridge.retire_surface(gl, egl, egl_display, surface.surface_id)?;
                            }
                            if let Some(old) = self.surfaces.resources.remove(&surface.surface_id) {
                                destroy_surface_resource(gl, egl, egl_display, old);
                            }
                            continue;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            if egl.get_current_context() != previous_context
                                || egl.get_current_display() != Some(egl_display)
                            {
                                return Err(error);
                            }
                            eprintln!(
                                "Typhon direct YUV import rejected: {error}; using Vulkan fallback"
                            );
                        }
                    }
                }
            }
            // Partial color conversion is only legal when the uploaded
            // SHM source also retains a proven damage baseline. A source
            // recreation or full resync forces a complete RGB refresh.
            let partial_shm_source = if !surface.buffer.rgb_transfer().is_identity()
                && self.rgb_color.is_some() && surface.cpu_pixels().is_some() && sync_state.authoritative
                && inputs.canonical.iter().any(|current| super::rgb_color::same_rgb_snapshot(current,surface))
            {
                self.surfaces.resources.get(&surface.surface_id).and_then(|resource| {
                    match resource {
                        EglSurfaceResource::Uploaded { image, shm_synced_commit: Some(_) }
                            if matches!(resource.update_for(surface,sync_state),
                                EglSurfaceResourceUpdate::Reuse | EglSurfaceResourceUpdate::ReuseShm | EglSurfaceResourceUpdate::UploadDamage)
                            => Some(image.texture),
                        _ => None,
                    }
                })
            } else {None};
            if let Err(error)=self.realize_surface_resource(gl, egl, egl_display, surface, sync_state, telemetry){
                if let Some(store)=self.rgb_color.as_mut(){store.invalidate(surface.surface_id);}
                return Err(error);
            }
            if !surface.buffer.rgb_transfer().is_identity() {
                let source = match self.surfaces.resources.get(&surface.surface_id) {
                    Some(EglSurfaceResource::Uploaded { image, .. }) if surface.cpu_pixels().is_some() => Some(image.texture),
                    Some(EglSurfaceResource::Dmabuf { key }) if surface.dmabuf_handle()
                        .is_some_and(|h| *key == DmabufImageKey::from_handle(surface.buffer_id(), h)) =>
                        self.dmabuf.texture_for_key(key),
                    _ => None,
                };
                let Some(source)=source else {
                    if let Some(store)=self.rgb_color.as_mut(){store.invalidate(surface.surface_id);}
                    return Err(std::io::Error::other("missing exact RGB source texture").into());
                };
                if self.rgb_color.is_none() {
                    self.rgb_color = Some(Box::new(super::rgb_color::RgbColorStore::new(gl)?));
                }
                let store = self.rgb_color.as_mut().unwrap();
                if let Some(handle) = surface.dmabuf_handle() {
                    store.prepare_dmabuf(gl, egl, egl_display, surface, source, handle, sync_state.authoritative.then_some(sync_state.current_commit.0))?;
                } else {
                    store.prepare_shm(gl, surface, source, sync_state, partial_shm_source == Some(source))?;
                }
            }
        }
        self.publish_current_dmabuf_owner_metrics(telemetry);
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::egl_renderer) fn qualify_external_rgb_snapshot(
        &mut self,gl:&glow::Context,egl:&EglInstance,display:egl::Display,
        surface:&RenderableSurface,expected:&[u8],telemetry:&mut ResourceTelemetry<'_>,
    )->RendererResult<()>{
        let handle=surface.dmabuf_handle().ok_or_else(||std::io::Error::other("external RGB buffer missing"))?;
        if !handle.rgb_transfer_candidate() || surface.buffer.rgb_transfer().is_identity(){
            return Err(std::io::Error::other("external RGB candidate rejected").into());
        }
        self.realize_surface_resource(gl,egl,display,surface,SurfaceResourceSyncState{
            surface_id:surface.surface_id,complete_since:None,current_commit:SurfaceCommitCounter::default(),authoritative:false,
        },telemetry)?;
        let key=DmabufImageKey::from_handle(surface.buffer_id(),handle);
        let source=self.dmabuf.texture_for_key(&key).ok_or_else(||std::io::Error::other("external RGB import unavailable"))?;
        if self.rgb_color.is_none(){
            self.rgb_color=Some(Box::new(super::rgb_color::RgbColorStore::new(gl)?));
        }
        self.rgb_color.as_mut().unwrap().qualify_external_snapshot(gl,egl,display,surface,source,expected)
    }

    fn realize_surface_resource(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        surface: &RenderableSurface,
        sync_state: SurfaceResourceSyncState,
        telemetry: &mut ResourceTelemetry<'_>,
    ) -> RendererResult<()> {
        #[cfg(feature = "vulkan-yuv")]
        if surface.buffer.yuv_conversion().is_some() && super::yuv_vulkan::experimental_enabled() {
            // Never fall through to a regular TEXTURE_2D YUV import.
            // Ordinary import rejection and transient pool pressure are
            // surface-local failures, not fatal compositor errors.
            let previous = egl.get_current_context();
            let result = (|| -> RendererResult<()> {
                if !super::yuv_vulkan::qualified_experimental_surface(surface) {
                    return Err(
                        std::io::Error::other("YUV surface outside experimental contract").into(),
                    );
                }
                if self.yuv_vulkan.is_none() {
                    self.yuv_vulkan = Some(Box::new(super::yuv_vulkan::YuvRenderBridge::new(
                        egl,
                        egl_display,
                    )?));
                }
                self.yuv_vulkan.as_mut().unwrap().prepare_committed_surface(
                    gl,
                    egl,
                    egl_display,
                    surface,
                )
            })();
            if let Some(old) = self.surfaces.resources.remove(&surface.surface_id) {
                destroy_surface_resource(gl, egl, egl_display, old);
            }
            match result {
                Ok(()) => {
                    self.dmabuf
                        .failed_surface_generations
                        .remove(&surface.surface_id);
                }
                Err(error) => {
                    // Do not hide device loss or a failure to establish
                    // GPU completion. A safe frame/release is not proven.
                    if error.downcast_ref::<oblivion_one::render_backend::vulkan_yuv::YuvCompletionFailure>().is_some()
                        || error.downcast_ref::<ash::vk::Result>()==Some(&ash::vk::Result::ERROR_DEVICE_LOST)
                        || matches!(error.downcast_ref::<egl::Error>(),Some(egl::Error::ContextLost | egl::Error::BadContext))
                        || egl.get_current_context()!=previous || egl.get_current_display()!=Some(egl_display){
                        return Err(error);
                    }
                    if let Some(bridge) = self.yuv_vulkan.as_mut() {
                        bridge.retire_surface(gl, egl, egl_display, surface.surface_id)?;
                    }
                    if self
                        .dmabuf
                        .failed_surface_generations
                        .insert(surface.surface_id, surface.generation)
                        != Some(surface.generation)
                    {
                        eprintln!(
                            "Typhon YUV surface {} generation {} unavailable: {error}",
                            surface.surface_id, surface.generation
                        );
                    }
                }
            }
            return Ok(());
        }
        let update = self
            .surfaces
            .resources
            .get(&surface.surface_id)
            .map_or(EglSurfaceResourceUpdate::Recreate, |resource| {
                resource.update_for(surface, sync_state)
            });
        match update {
            EglSurfaceResourceUpdate::Reuse => return Ok(()),
            EglSurfaceResourceUpdate::ReuseShm => {
                if let Some(resource) = self.surfaces.resources.get_mut(&surface.surface_id) {
                    resource.advance_shm_sync_baseline(sync_state.current_commit);
                }
                return Ok(());
            }
            EglSurfaceResourceUpdate::ReuseDmabuf => {
                let key = surface
                    .dmabuf_handle()
                    .map(|handle| DmabufImageKey::from_handle(surface.buffer_id(), handle));
                if key
                    .as_ref()
                    .is_some_and(|key| self.dmabuf.contains_live_key(key))
                {
                    self.dmabuf.note_current_resource_reuse(telemetry);
                    return Ok(());
                }
                self.switch_dmabuf_surface_resource(gl, egl, egl_display, surface, telemetry)?;
                return Ok(());
            }
            EglSurfaceResourceUpdate::UploadDamage | EglSurfaceResourceUpdate::FullShmResync => {
                if let Some(resource) = self.surfaces.resources.get_mut(&surface.surface_id) {
                    let force_full = update == EglSurfaceResourceUpdate::FullShmResync;
                    telemetry.shm_upload_bytes(resource.write_shm_damage(
                        gl,
                        surface,
                        force_full,
                        sync_state.current_commit,
                        &mut self.upload,
                    ));
                    if force_full {
                        telemetry.shm_full_resync();
                    }
                }
                return Ok(());
            }
            EglSurfaceResourceUpdate::Recreate if surface.dmabuf_handle().is_some() => {
                self.switch_dmabuf_surface_resource(gl, egl, egl_display, surface, telemetry)?;
                return Ok(());
            }
            EglSurfaceResourceUpdate::Recreate => {}
            EglSurfaceResourceUpdate::UnsupportedBuffer => {
                if let Some(resource) = self.surfaces.resources.remove(&surface.surface_id) {
                    destroy_surface_resource(gl, egl, egl_display, resource);
                }
                return Ok(());
            }
        }

        if let Some(old) = self.surfaces.resources.remove(&surface.surface_id) {
            destroy_surface_resource(gl, egl, egl_display, old);
        }
        let result = create_surface_resource(
            gl,
            surface,
            (surface.cpu_pixels().is_some() && sync_state.authoritative)
                .then_some(sync_state.current_commit),
            &mut self.upload,
        );
        match result {
            Ok(resource) => {
                telemetry.shm_upload_bytes(surface_upload_byte_len(surface));
                self.dmabuf
                    .failed_surface_generations
                    .remove(&surface.surface_id);
                self.surfaces.resources.insert(surface.surface_id, resource);
            }
            Err(error) => {
                eprintln!(
                    "oblivion-one compositor: failed to realize surface {} on EGL/GLES: {error}",
                    surface.surface_id
                );
            }
        }
        Ok(())
    }

    fn switch_dmabuf_surface_resource(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        surface: &RenderableSurface,
        telemetry: &mut ResourceTelemetry<'_>,
    ) -> RendererResult<()> {
        let Some(handle) = surface.dmabuf_handle() else {
            return Ok(());
        };
        let key = DmabufImageKey::from_handle(surface.buffer_id(), handle);
        self.dmabuf.evict_dead(gl, egl, egl_display, telemetry);
        let previous = self.surfaces.resources.remove(&surface.surface_id);
        let path = if previous.is_some() {
            DmabufImportPath::Replacement
        } else {
            DmabufImportPath::Initial
        };

        if self.dmabuf.lookup_texture(&key, telemetry).is_some() {
            if native_egl_debug_enabled()
                && let Some(context) = DmabufImportDiagnosticContext::from_surface(
                    surface,
                    path,
                    DmabufImportRegistryState::Hit,
                )
            {
                log_dmabuf_import_context(
                    context,
                    "resource_selected",
                    "registry",
                    true,
                    None,
                    "success",
                );
            }
            let old = self
                .surfaces
                .resources
                .insert(surface.surface_id, EglSurfaceResource::Dmabuf { key });
            if let Some(old) = old.or(previous) {
                destroy_surface_resource(gl, egl, egl_display, old);
            }
            return Ok(());
        }

        if native_egl_debug_enabled() {
            eprintln!(
                "oblivion-one compositor: dmabuf registry=miss surface={} key={key:?} layout={:?}",
                surface.surface_id,
                surface.dmabuf_handle(),
            );
        }
        if let Some(old) = previous {
            destroy_surface_resource(gl, egl, egl_display, old);
        }

        let result = self
            .dmabuf
            .importer()
            .create_resource(gl, egl, egl_display, handle);
        let context = DmabufImportDiagnosticContext::from_surface(
            surface,
            path,
            DmabufImportRegistryState::Miss,
        )
        .expect("switching a DMA-BUF resource requires a DMA-BUF surface");
        if let Some(image) = self
            .dmabuf
            .settle_import_result(result, context, telemetry)?
        {
            self.dmabuf.note_import_success(telemetry);
            self.dmabuf.insert_import(
                key.clone(),
                surface.buffer_identity().downgrade(),
                image,
                telemetry,
            );
            self.surfaces
                .resources
                .insert(surface.surface_id, EglSurfaceResource::Dmabuf { key });
        }
        Ok(())
    }
}

fn create_surface_resource(
    gl: &glow::Context,
    surface: &RenderableSurface,
    shm_synced_commit: Option<SurfaceCommitCounter>,
    upload: &mut UploadScratch,
) -> RendererResult<EglSurfaceResource> {
    if surface.cpu_pixels().is_none() {
        return Err(std::io::Error::other("surface has no importable buffer").into());
    }

    let buffer_size = surface.buffer_size();
    let mut image = create_uploaded_argb_resource(
        gl,
        buffer_size.width,
        buffer_size.height,
        crate::gpu_residency::GpuResourceClass::ShmUploadTextureBacking,
    )?;
    write_surface_pixels_to_resource(gl, &image, surface, true, upload);
    image.generation = surface.generation;

    Ok(EglSurfaceResource::Uploaded {
        image,
        shm_synced_commit,
    })
}

fn surface_upload_byte_len(surface: &RenderableSurface) -> usize {
    let size = surface.buffer_size();
    (size.width as usize)
        .saturating_mul(size.height as usize)
        .saturating_mul(4)
}
