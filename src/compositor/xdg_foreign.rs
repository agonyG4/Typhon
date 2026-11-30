//! `zxdg_exporter_v2`/`zxdg_importer_v2` (and their v1 twins, which
//! xdg-desktop-portal-gtk still imports with): one client exports its
//! toplevel as a handle, another imports the handle and makes one of its own
//! toplevels a child of it. Portal dialogs (file chooser, screencast picker)
//! use this to sit on top of the window that asked for them.
//!
//! v1 and v2 share one handle table, so a GTK4 export (v2) can be imported by
//! a GTK3 portal (v1).

use std::collections::HashMap;
use std::io::Read;

use wayland_protocols::xdg::foreign::{zv1, zv2};

use super::*;

#[derive(Debug, Clone)]
enum ImportedResource {
    V1(zv1::server::zxdg_imported_v1::ZxdgImportedV1),
    V2(zv2::server::zxdg_imported_v2::ZxdgImportedV2),
}

impl ImportedResource {
    fn id(&self) -> ObjectId {
        match self {
            Self::V1(resource) => resource.id(),
            Self::V2(resource) => resource.id(),
        }
    }

    fn destroyed(&self) {
        match self {
            Self::V1(resource) => resource.destroyed(),
            Self::V2(resource) => resource.destroyed(),
        }
    }
}

#[derive(Debug)]
struct ImportRecord {
    resource: ImportedResource,
    handle: String,
    /// Toplevels this import made children of the exported toplevel.
    children: Vec<u32>,
}

#[derive(Debug, Default)]
pub(super) struct XdgForeignState {
    /// Handle → exported toplevel surface.
    exports: HashMap<String, u32>,
    /// Exported object → its handle.
    exported_objects: HashMap<ObjectId, String>,
    imports: Vec<ImportRecord>,
}

pub(super) fn register_xdg_foreign_globals(display: &DisplayHandle) {
    use zv1::server::{zxdg_exporter_v1, zxdg_importer_v1};
    use zv2::server::{zxdg_exporter_v2, zxdg_importer_v2};
    display.create_global::<CompositorState, zxdg_exporter_v2::ZxdgExporterV2, _>(
        protocols::versions::ZXDG_EXPORTER_V2,
        (),
    );
    display.create_global::<CompositorState, zxdg_importer_v2::ZxdgImporterV2, _>(
        protocols::versions::ZXDG_IMPORTER_V2,
        (),
    );
    display.create_global::<CompositorState, zxdg_exporter_v1::ZxdgExporterV1, _>(
        protocols::versions::ZXDG_EXPORTER_V1,
        (),
    );
    display.create_global::<CompositorState, zxdg_importer_v1::ZxdgImporterV1, _>(
        protocols::versions::ZXDG_IMPORTER_V1,
        (),
    );
}

/// 128 random bits as hex; a handle is a capability to parent windows to the
/// exported toplevel, so it must not be guessable.
fn random_handle() -> String {
    let mut bytes = [0_u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes));
    if read.is_err() {
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or_default(),
            );
            chunk.copy_from_slice(&hasher.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl CompositorState {
    /// Export an xdg_toplevel; `None` when the surface is not one.
    fn foreign_export(&mut self, exported: ObjectId, surface_id: u32) -> Option<String> {
        if !self.toplevel_surfaces.contains_key(&surface_id) {
            return None;
        }
        let handle = random_handle();
        self.xdg_foreign.exports.insert(handle.clone(), surface_id);
        self.xdg_foreign
            .exported_objects
            .insert(exported, handle.clone());
        Some(handle)
    }

    fn foreign_unexport_object(&mut self, exported: &ObjectId) {
        if let Some(handle) = self.xdg_foreign.exported_objects.remove(exported) {
            self.foreign_unexport(&handle);
        }
    }

    /// Withdraw a handle: its imports are told `destroyed` and the parent
    /// links they made are dropped.
    fn foreign_unexport(&mut self, handle: &str) {
        let Some(parent_surface_id) = self.xdg_foreign.exports.remove(handle) else {
            return;
        };
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.xdg_foreign.imports)
            .into_iter()
            .partition(|import| import.handle == handle);
        self.xdg_foreign.imports = kept;
        for import in gone {
            import.resource.destroyed();
            self.foreign_release_children(parent_surface_id, &import.children);
        }
    }

    /// The exported toplevel went away.
    pub(in crate::compositor) fn xdg_foreign_surface_gone(&mut self, surface_id: u32) {
        let handles: Vec<String> = self
            .xdg_foreign
            .exports
            .iter()
            .filter(|(_, exported)| **exported == surface_id)
            .map(|(handle, _)| handle.clone())
            .collect();
        for handle in handles {
            self.foreign_unexport(&handle);
        }
        for import in &mut self.xdg_foreign.imports {
            import.children.retain(|child| *child != surface_id);
        }
    }

    /// Track an import; returns whether the handle names a live export.
    fn foreign_import(&mut self, resource: ImportedResource, handle: String) -> bool {
        let valid = self.xdg_foreign.exports.contains_key(&handle);
        if valid {
            self.xdg_foreign.imports.push(ImportRecord {
                resource,
                handle,
                children: Vec::new(),
            });
        } else {
            resource.destroyed();
        }
        valid
    }

    /// `Err` when the child is not an xdg_toplevel.
    fn foreign_set_parent_of(
        &mut self,
        imported: &ObjectId,
        child_surface_id: u32,
    ) -> Result<(), ()> {
        if !self.toplevel_surfaces.contains_key(&child_surface_id) {
            return Err(());
        }
        let Some(import) = self
            .xdg_foreign
            .imports
            .iter()
            .find(|import| import.resource.id() == *imported)
        else {
            // An import whose export is gone is inert.
            return Ok(());
        };
        let Some(parent_surface_id) = self.xdg_foreign.exports.get(&import.handle).copied() else {
            return Ok(());
        };
        if self
            .set_toplevel_parent(child_surface_id, Some(parent_surface_id))
            .is_ok()
            && let Some(import) = self
                .xdg_foreign
                .imports
                .iter_mut()
                .find(|import| import.resource.id() == *imported)
            && !import.children.contains(&child_surface_id)
        {
            import.children.push(child_surface_id);
        }
        Ok(())
    }

    fn foreign_unimport(&mut self, imported: &ObjectId) {
        let Some(index) = self
            .xdg_foreign
            .imports
            .iter()
            .position(|import| import.resource.id() == *imported)
        else {
            return;
        };
        let import = self.xdg_foreign.imports.remove(index);
        if let Some(parent_surface_id) = self.xdg_foreign.exports.get(&import.handle).copied() {
            self.foreign_release_children(parent_surface_id, &import.children);
        }
    }

    /// Drop the parent link of children still parented to the export.
    fn foreign_release_children(&mut self, parent_surface_id: u32, children: &[u32]) {
        let parent_window = self.window_id_for_surface(parent_surface_id);
        for child in children {
            let still_child = self
                .window_id_for_surface(*child)
                .and_then(|window_id| self.window(window_id))
                .is_some_and(|window| {
                    parent_window.is_some() && window.relationships.parent == parent_window
                });
            if still_child {
                let _ = self.set_toplevel_parent(*child, None);
            }
        }
    }
}

macro_rules! foreign_dispatch {
    (
        $version:ident,
        $exporter:ident :: $Exporter:ident,
        $exported:ident :: $Exported:ident,
        $importer:ident :: $Importer:ident,
        $imported:ident :: $Imported:ident,
        $Export:ident,
        $Import:ident,
        $wrap:ident,
        $exporter_error:expr,
        $imported_error:expr
    ) => {
        impl GlobalDispatch<$version::server::$exporter::$Exporter, ()> for CompositorState {
            fn bind(
                _state: &mut Self,
                _handle: &DisplayHandle,
                _client: &Client,
                resource: New<$version::server::$exporter::$Exporter>,
                _global_data: &(),
                data_init: &mut DataInit<'_, Self>,
            ) {
                data_init.init(resource, ());
            }
        }

        impl Dispatch<$version::server::$exporter::$Exporter, ()> for CompositorState {
            fn request(
                state: &mut Self,
                client: &Client,
                resource: &$version::server::$exporter::$Exporter,
                request: $version::server::$exporter::Request,
                _data: &(),
                _handle: &DisplayHandle,
                data_init: &mut DataInit<'_, Self>,
            ) {
                if let $version::server::$exporter::Request::$Export { id, surface } = request {
                    let exported = data_init.init(id, ());
                    match state.foreign_export(exported.id(), compositor_surface_id(&surface)) {
                        Some(handle) => exported.handle(handle),
                        None => state.post_protocol_error_deferred(
                            client,
                            resource,
                            $exporter_error,
                            "surface is not an xdg_toplevel",
                        ),
                    }
                }
            }
        }

        impl Dispatch<$version::server::$exported::$Exported, ()> for CompositorState {
            fn request(
                state: &mut Self,
                _client: &Client,
                resource: &$version::server::$exported::$Exported,
                _request: $version::server::$exported::Request,
                _data: &(),
                _handle: &DisplayHandle,
                _data_init: &mut DataInit<'_, Self>,
            ) {
                // Destroy is the only request.
                state.foreign_unexport_object(&resource.id());
            }

            fn destroyed(
                state: &mut Self,
                _client: ClientId,
                resource: &$version::server::$exported::$Exported,
                _data: &(),
            ) {
                state.foreign_unexport_object(&resource.id());
            }
        }

        impl GlobalDispatch<$version::server::$importer::$Importer, ()> for CompositorState {
            fn bind(
                _state: &mut Self,
                _handle: &DisplayHandle,
                _client: &Client,
                resource: New<$version::server::$importer::$Importer>,
                _global_data: &(),
                data_init: &mut DataInit<'_, Self>,
            ) {
                data_init.init(resource, ());
            }
        }

        impl Dispatch<$version::server::$importer::$Importer, ()> for CompositorState {
            fn request(
                state: &mut Self,
                _client: &Client,
                _resource: &$version::server::$importer::$Importer,
                request: $version::server::$importer::Request,
                _data: &(),
                _handle: &DisplayHandle,
                data_init: &mut DataInit<'_, Self>,
            ) {
                if let $version::server::$importer::Request::$Import { id, handle } = request {
                    let imported = data_init.init(id, ());
                    state.foreign_import(ImportedResource::$wrap(imported), handle);
                }
            }
        }

        impl Dispatch<$version::server::$imported::$Imported, ()> for CompositorState {
            fn request(
                state: &mut Self,
                client: &Client,
                resource: &$version::server::$imported::$Imported,
                request: $version::server::$imported::Request,
                _data: &(),
                _handle: &DisplayHandle,
                _data_init: &mut DataInit<'_, Self>,
            ) {
                match request {
                    $version::server::$imported::Request::SetParentOf { surface } => {
                        if state
                            .foreign_set_parent_of(&resource.id(), compositor_surface_id(&surface))
                            .is_err()
                        {
                            state.post_protocol_error_deferred(
                                client,
                                resource,
                                $imported_error,
                                "surface is not an xdg_toplevel",
                            );
                        }
                    }
                    _ => state.foreign_unimport(&resource.id()),
                }
            }

            fn destroyed(
                state: &mut Self,
                _client: ClientId,
                resource: &$version::server::$imported::$Imported,
                _data: &(),
            ) {
                state.foreign_unimport(&resource.id());
            }
        }
    };
}

foreign_dispatch!(
    zv2,
    zxdg_exporter_v2::ZxdgExporterV2,
    zxdg_exported_v2::ZxdgExportedV2,
    zxdg_importer_v2::ZxdgImporterV2,
    zxdg_imported_v2::ZxdgImportedV2,
    ExportToplevel,
    ImportToplevel,
    V2,
    zv2::server::zxdg_exporter_v2::Error::InvalidSurface,
    zv2::server::zxdg_imported_v2::Error::InvalidSurface
);

// v1 has no error enums; 0 is the conventional first error code.
foreign_dispatch!(
    zv1,
    zxdg_exporter_v1::ZxdgExporterV1,
    zxdg_exported_v1::ZxdgExportedV1,
    zxdg_importer_v1::ZxdgImporterV1,
    zxdg_imported_v1::ZxdgImportedV1,
    Export,
    Import,
    V1,
    0_u32,
    0_u32
);
