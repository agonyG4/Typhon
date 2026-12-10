use wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_output_v1, wp_color_management_surface_feedback_v1,
    wp_color_management_surface_v1, wp_color_manager_v1, wp_image_description_creator_icc_v1,
    wp_image_description_creator_params_v1, wp_image_description_info_v1, wp_image_description_v1,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};

use super::{
    CompositorState,
    protocols::versions,
    state_data::{PendingSurfaceAttachment, SurfaceData},
};
use crate::render_backend::buffer::SurfaceRgbTransfer;
use std::sync::Mutex;
use wayland_server::{
    backend::{ClientId, ObjectId},
    protocol::wl_surface,
};

pub(super) type PendingColorInfo = wp_image_description_info_v1::WpImageDescriptionInfoV1;

const SRGB_IMAGE_DESCRIPTION_ID: u32 = 1;
const RENDER_INTENT_PERCEPTUAL: u32 = 0;
const FEATURE_PARAMETRIC: u32 = 1;
const PRIMARIES_SRGB: u32 = 1;
const TRANSFER_FUNCTION_COMPOUND_POWER_2_4: u32 = 14;
const TRANSFER_FUNCTION_SRGB: u32 = 9;
const ERROR_UNSUPPORTED_FEATURE: u32 = 0;
const CAUSE_UNSUPPORTED: u32 = 1;

/// Surface-owned, double-buffered state. No allocation on surfaces
/// which never create a color management object. Submitted state is
/// distinct from the captured delta published by the SurfaceTree.
#[derive(Debug, Default)]
pub(super) struct SurfaceColorState {
    owner: Option<ObjectId>,
    pending: Option<SurfaceRgbTransfer>,
    submitted: SurfaceRgbTransfer,
}
impl SurfaceColorState {
    fn capture(&mut self, attachment: bool) -> Option<SurfaceRgbTransfer> {
        let changed = self.pending.take();
        if let Some(value) = changed {
            self.submitted = value;
        }
        if changed.is_some() || attachment {
            Some(self.submitted)
        } else {
            None
        }
    }
}
pub(super) fn capture_surface_color(
    data: &SurfaceData,
    attachment: Option<&PendingSurfaceAttachment>,
) -> Option<SurfaceRgbTransfer> {
    data.image_color
        .get()?
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .capture(attachment.is_some())
}

#[derive(Debug)]
struct SurfaceColorObject {
    surface: wayland_server::Weak<wl_surface::WlSurface>,
}
#[derive(Debug)]
struct OutputColorObject {
    // Keep the global identity, not the client wl_output object.
    output: Option<crate::core::OutputId>,
}

#[derive(Debug, Clone, Copy)]
struct DescriptionData {
    transfer: Option<SurfaceRgbTransfer>,
    information: bool,
}
impl DescriptionData {
    const PREFERRED: Self = Self {
        transfer: Some(SurfaceRgbTransfer::Srgb),
        information: true,
    };
    const FAILED: Self = Self {
        transfer: None,
        information: false,
    };
}
#[derive(Debug, Default)]
struct ParametricDescription {
    transfer: Option<SurfaceRgbTransfer>,
    primaries_set: bool,
}
impl ParametricDescription {
    // v1's deprecated sRGB name and the exact v2+ compound curve are
    // the only currently admissible descriptions. In particular gamma22
    // is NOT an alias for the piecewise sRGB encoding.
    fn set_transfer(
        &mut self,
        version: u32,
        value: u32,
    ) -> Result<(), wp_image_description_creator_params_v1::Error> {
        use wp_image_description_creator_params_v1::Error;
        if self.transfer.is_some() {
            return Err(Error::AlreadySet);
        }
        if value
            != if version >= 2 {
                TRANSFER_FUNCTION_COMPOUND_POWER_2_4
            } else {
                TRANSFER_FUNCTION_SRGB
            }
        {
            return Err(Error::InvalidTf);
        }
        self.transfer = Some(SurfaceRgbTransfer::Srgb);
        Ok(())
    }
    fn set_primaries(
        &mut self,
        value: u32,
    ) -> Result<(), wp_image_description_creator_params_v1::Error> {
        use wp_image_description_creator_params_v1::Error;
        if self.primaries_set {
            return Err(Error::AlreadySet);
        }
        if value != PRIMARIES_SRGB {
            return Err(Error::InvalidPrimariesNamed);
        }
        self.primaries_set = true;
        Ok(())
    }
    fn description(&self) -> Option<DescriptionData> {
        self.primaries_set
            .then_some(DescriptionData {
                transfer: self.transfer,
                information: false,
            })
            .filter(|d| d.transfer.is_some())
    }
}

pub(super) fn register_color_management_global(display: &DisplayHandle) {
    display.create_global::<CompositorState, wp_color_manager_v1::WpColorManagerV1, _>(
        versions::WP_COLOR_MANAGER_V1,
        (),
    );
}

impl GlobalDispatch<wp_color_manager_v1::WpColorManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wp_color_manager_v1::WpColorManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        // Version 2 deprecates the ambiguous sRGB transfer function; a
        // compositor must not advertise deprecated names to such clients.
        send_supported_color_manager_state(&manager);
    }
}

impl Dispatch<wp_color_manager_v1::WpColorManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wp_color_manager_v1::WpColorManagerV1,
        request: wp_color_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_manager_v1::Request::Destroy => {}
            wp_color_manager_v1::Request::GetOutput { id, output } => {
                let output = state
                    .output_resources
                    .iter()
                    .find(|binding| binding.resource.id() == output.id())
                    .map(|binding| binding.output_id);
                data_init.init(id, OutputColorObject { output });
            }
            wp_color_manager_v1::Request::GetSurface { id, surface } => {
                let object = data_init.init(
                    id,
                    SurfaceColorObject {
                        surface: surface.downgrade(),
                    },
                );
                if let Some(data) = surface.data::<SurfaceData>() {
                    let mut record = data
                        .image_color
                        .get_or_init(Default::default)
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if record.owner.is_some() {
                        drop(record);
                        state.post_protocol_error(
                            client,
                            resource,
                            wp_color_manager_v1::Error::SurfaceExists,
                            "surface already has a color management object",
                        );
                        return;
                    }
                    record.owner = Some(object.id());
                }
            }
            wp_color_manager_v1::Request::GetSurfaceFeedback { id, surface } => {
                let feedback = data_init.init(
                    id,
                    SurfaceColorObject {
                        surface: surface.downgrade(),
                    },
                );
                send_preferred_surface_color_description(&feedback);
            }
            wp_color_manager_v1::Request::CreateParametricCreator { obj } => {
                data_init.init(obj, Mutex::<ParametricDescription>::default());
            }
            wp_color_manager_v1::Request::GetImageDescription {
                image_description, ..
            } => {
                // Typhon never hands out wp_image_description_reference_v1
                // objects, so no reference can name a description it knows.
                let image_description = data_init.init(image_description, DescriptionData::FAILED);
                let _ = image_description.send_event(wp_image_description_v1::Event::Failed {
                    cause: WEnum::Unknown(CAUSE_UNSUPPORTED),
                    msg: "image description references are not supported".to_string(),
                });
            }
            wp_color_manager_v1::Request::CreateWindowsBt2100 { image_description } => {
                data_init.init(image_description, DescriptionData::FAILED);
                state.post_protocol_error(
                    client,
                    resource,
                    ERROR_UNSUPPORTED_FEATURE,
                    "windows_bt2100 is not an advertised feature".to_string(),
                );
            }
            wp_color_manager_v1::Request::CreateIccCreator { obj } => {
                data_init.init(obj, ());
                state.post_protocol_error(
                    client,
                    resource,
                    ERROR_UNSUPPORTED_FEATURE,
                    "ICC color descriptions are not supported yet".to_string(),
                );
            }
            _ => {
                state.post_protocol_error(
                    client,
                    resource,
                    ERROR_UNSUPPORTED_FEATURE,
                    "color management request is not supported yet".to_string(),
                );
            }
        }
    }
}

impl Dispatch<wp_color_management_output_v1::WpColorManagementOutputV1, OutputColorObject>
    for CompositorState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wp_color_management_output_v1::WpColorManagementOutputV1,
        request: wp_color_management_output_v1::Request,
        data: &OutputColorObject,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_management_output_v1::Request::Destroy => {}
            wp_color_management_output_v1::Request::GetImageDescription { image_description } => {
                if data
                    .output
                    .is_some_and(|id| state.logical_output(id).is_some())
                {
                    let image_description =
                        data_init.init(image_description, DescriptionData::PREFERRED);
                    send_image_description_ready(&image_description);
                } else {
                    let image_description =
                        data_init.init(image_description, DescriptionData::FAILED);
                    image_description.failed(
                        wp_image_description_v1::Cause::NoOutput,
                        "output no longer exists".to_owned(),
                    );
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_color_management_surface_v1::WpColorManagementSurfaceV1, SurfaceColorObject>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wp_color_management_surface_v1::WpColorManagementSurfaceV1,
        request: wp_color_management_surface_v1::Request,
        object: &SurfaceColorObject,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use wp_color_management_surface_v1::{Error, Request};
        let Some(surface) = object.surface.upgrade().ok().filter(Resource::is_alive) else {
            if !matches!(request, Request::Destroy) {
                state.post_protocol_error(
                    client,
                    resource,
                    Error::Inert,
                    "color surface destroyed",
                );
            }
            return;
        };
        let Some(data) = surface.data::<SurfaceData>() else {
            return;
        };
        let Some(record) = data.image_color.get() else {
            return;
        };
        let mut record = record.lock().unwrap_or_else(|e| e.into_inner());
        if record.owner.as_ref() != Some(&resource.id()) {
            return;
        }
        match request {
            Request::Destroy => {
                record.owner = None;
                record.pending = Some(SurfaceRgbTransfer::Srgb);
            }
            Request::UnsetImageDescription => record.pending = Some(SurfaceRgbTransfer::Srgb),
            Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let transfer = image_description
                    .data::<DescriptionData>()
                    .and_then(|d| d.transfer);
                let error = if transfer.is_none() {
                    Some(Error::ImageDescription)
                } else if !matches!(render_intent,WEnum::Value(v) if u32::from(v)==RENDER_INTENT_PERCEPTUAL)
                {
                    Some(Error::RenderIntent)
                } else {
                    None
                };
                if let Some(error) = error {
                    drop(record);
                    state.post_protocol_error(
                        client,
                        resource,
                        error,
                        "invalid or unsupported image description/intent",
                    );
                    return;
                }
                record.pending = transfer;
            }
            _ => {}
        }
    }
    fn destroyed(
        _: &mut Self,
        _: ClientId,
        resource: &wp_color_management_surface_v1::WpColorManagementSurfaceV1,
        object: &SurfaceColorObject,
    ) {
        if let Ok(surface) = object.surface.upgrade()
            && let Some(data) = surface.data::<SurfaceData>()
            && let Some(record) = data.image_color.get()
        {
            let mut record = record.lock().unwrap_or_else(|e| e.into_inner());
            if record.owner.as_ref() == Some(&resource.id()) {
                record.owner = None;
                record.pending = Some(SurfaceRgbTransfer::Srgb);
            }
        }
    }
}

impl
    Dispatch<
        wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1,
        SurfaceColorObject,
    > for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1,
        request: wp_color_management_surface_feedback_v1::Request,
        data: &SurfaceColorObject,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_management_surface_feedback_v1::Request::Destroy => {}
            wp_color_management_surface_feedback_v1::Request::GetPreferred {
                image_description,
            }
            | wp_color_management_surface_feedback_v1::Request::GetPreferredParametric {
                image_description,
            } => {
                if !data.surface.upgrade().is_ok_and(|s| s.is_alive()) {
                    data_init.init(image_description, DescriptionData::FAILED);
                    state.post_protocol_error(
                        client,
                        resource,
                        wp_color_management_surface_feedback_v1::Error::Inert,
                        "color feedback surface destroyed",
                    );
                    return;
                }
                let image_description =
                    data_init.init(image_description, DescriptionData::PREFERRED);
                send_image_description_ready(&image_description);
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_image_description_v1::WpImageDescriptionV1, DescriptionData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wp_image_description_v1::WpImageDescriptionV1,
        request: wp_image_description_v1::Request,
        data: &DescriptionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_image_description_v1::Request::Destroy => {}
            wp_image_description_v1::Request::GetInformation { information } => {
                let information = data_init.init(information, ());
                if data.transfer.is_none() || !data.information {
                    let error = if data.transfer.is_none() {
                        wp_image_description_v1::Error::NotReady
                    } else {
                        wp_image_description_v1::Error::NoInformation
                    };
                    state.post_protocol_error(
                        client,
                        resource,
                        error,
                        "image description information unavailable",
                    );
                    return;
                }
                state.pending_color_info.push(information);
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_image_description_info_v1::WpImageDescriptionInfoV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wp_image_description_info_v1::WpImageDescriptionInfoV1,
        _request: wp_image_description_info_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl
    Dispatch<
        wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
        Mutex<ParametricDescription>,
    > for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
        request: wp_image_description_creator_params_v1::Request,
        data: &Mutex<ParametricDescription>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        use wp_image_description_creator_params_v1::{Error, Request};
        let mut params = data.lock().unwrap_or_else(|e| e.into_inner());
        let error = match request {
            Request::SetTfNamed { tf } => params
                .set_transfer(
                    resource.version(),
                    match tf {
                        WEnum::Value(v) => u32::from(v),
                        WEnum::Unknown(v) => v,
                    },
                )
                .err(),
            Request::SetPrimariesNamed { primaries } => params
                .set_primaries(match primaries {
                    WEnum::Value(v) => u32::from(v),
                    WEnum::Unknown(v) => v,
                })
                .err(),
            Request::Create { image_description } => {
                let description = params.description();
                let object = init.init(
                    image_description,
                    description.unwrap_or(DescriptionData::FAILED),
                );
                if description.is_some() {
                    send_image_description_ready(&object);
                    None
                } else {
                    Some(Error::IncompleteSet)
                }
            }
            _ => Some(Error::UnsupportedFeature),
        };
        if let Some(error) = error {
            drop(params);
            state.post_protocol_error(
                client,
                resource,
                error,
                "invalid or unsupported color description parameters",
            );
        }
    }
}

impl Dispatch<wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1, ()>
    for CompositorState
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1,
        request: wp_image_description_creator_icc_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_image_description_creator_icc_v1::Request::Create { image_description } = request
        {
            let image_description = data_init.init(image_description, DescriptionData::FAILED);
            let _ = image_description.send_event(wp_image_description_v1::Event::Failed {
                cause: WEnum::Unknown(CAUSE_UNSUPPORTED),
                msg: "ICC color descriptions are not supported yet".to_string(),
            });
        }
    }
}

fn send_supported_color_manager_state(manager: &wp_color_manager_v1::WpColorManagerV1) {
    let _ = manager.send_event(wp_color_manager_v1::Event::SupportedFeature {
        feature: WEnum::Unknown(FEATURE_PARAMETRIC),
    });
    let _ = manager.send_event(wp_color_manager_v1::Event::SupportedPrimariesNamed {
        primaries: WEnum::Unknown(PRIMARIES_SRGB),
    });
    let _ = manager.send_event(wp_color_manager_v1::Event::SupportedTfNamed {
        tf: WEnum::Unknown(if manager.version() >= 2 {
            TRANSFER_FUNCTION_COMPOUND_POWER_2_4
        } else {
            TRANSFER_FUNCTION_SRGB
        }),
    });
    let _ = manager.send_event(wp_color_manager_v1::Event::SupportedIntent {
        render_intent: WEnum::Unknown(RENDER_INTENT_PERCEPTUAL),
    });
    let _ = manager.send_event(wp_color_manager_v1::Event::Done);
}

fn send_preferred_surface_color_description(
    feedback: &wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1,
) {
    if feedback.version() >= 2 {
        let _ = feedback.send_event(
            wp_color_management_surface_feedback_v1::Event::PreferredChanged2 {
                identity_hi: 0,
                identity_lo: SRGB_IMAGE_DESCRIPTION_ID,
            },
        );
    } else {
        let _ = feedback.send_event(
            wp_color_management_surface_feedback_v1::Event::PreferredChanged {
                identity: SRGB_IMAGE_DESCRIPTION_ID,
            },
        );
    }
}

fn send_image_description_ready(image_description: &wp_image_description_v1::WpImageDescriptionV1) {
    if image_description.version() >= 2 {
        let _ = image_description.send_event(wp_image_description_v1::Event::Ready2 {
            identity_hi: 0,
            identity_lo: SRGB_IMAGE_DESCRIPTION_ID,
        });
    } else {
        let _ = image_description.send_event(wp_image_description_v1::Event::Ready {
            identity: SRGB_IMAGE_DESCRIPTION_ID,
        });
    }
}

fn send_srgb_image_description_info(info: &wp_image_description_info_v1::WpImageDescriptionInfoV1) {
    let _ = info.send_event(wp_image_description_info_v1::Event::PrimariesNamed {
        primaries: WEnum::Unknown(PRIMARIES_SRGB),
    });
    // Use the exact piecewise encoding, not the pure gamma 2.2 curve.
    let tf = if info.version() >= 2 {
        TRANSFER_FUNCTION_COMPOUND_POWER_2_4
    } else {
        TRANSFER_FUNCTION_SRGB
    };
    let _ = info.send_event(wp_image_description_info_v1::Event::TfNamed {
        tf: WEnum::Unknown(tf),
    });
    let _ = info.send_event(wp_image_description_info_v1::Event::Luminances {
        min_lum: 2000,
        max_lum: 80,
        reference_lum: 80,
    });
    let _ = info.send_event(wp_image_description_info_v1::Event::TargetLuminance {
        min_lum: 2000,
        max_lum: 80,
    });
    let _ = info.send_event(wp_image_description_info_v1::Event::Done);
}

pub(super) fn flush_pending_color_info(state: &mut CompositorState) {
    let pending = std::mem::take(&mut state.pending_color_info);
    for info in pending {
        send_srgb_image_description_info(&info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn color_description_parameters_require_complete_exact_versioned_encoding() {
        use wp_image_description_creator_params_v1::Error;
        for version in [1, 2, 3] {
            let mut p = ParametricDescription::default();
            assert!(p.description().is_none());
            assert_eq!(p.set_transfer(version, 2), Err(Error::InvalidTf));
            let (valid, invalid) = if version == 1 { (9, 14) } else { (14, 9) };
            assert_eq!(p.set_transfer(version, invalid), Err(Error::InvalidTf));
            p.set_transfer(version, valid).unwrap();
            assert!(p.description().is_none());
            assert_eq!(p.set_transfer(version, valid), Err(Error::AlreadySet));
            assert_eq!(p.set_primaries(99), Err(Error::InvalidPrimariesNamed));
            p.set_primaries(1).unwrap();
            assert_eq!(p.set_primaries(1), Err(Error::AlreadySet));
            let d = p.description().unwrap();
            assert_eq!(d.transfer, Some(SurfaceRgbTransfer::Srgb));
            assert!(!d.information);
        }
    }
    #[test]
    fn color_surface_capture_is_double_buffered_and_persists_across_attachment() {
        let data = SurfaceData::new(17);
        assert_eq!(capture_surface_color(&data, None), None);
        let mut state = SurfaceColorState::default();
        assert_eq!(state.capture(false), None);
        state.pending = Some(SurfaceRgbTransfer::Linear);
        assert_eq!(state.submitted, SurfaceRgbTransfer::Srgb);
        assert_eq!(state.capture(false), Some(SurfaceRgbTransfer::Linear));
        assert_eq!(state.capture(false), None);
        assert_eq!(state.capture(true), Some(SurfaceRgbTransfer::Linear));
        state.pending = Some(SurfaceRgbTransfer::Gamma22);
        state.pending = Some(SurfaceRgbTransfer::Srgb);
        assert_eq!(state.capture(false), Some(SurfaceRgbTransfer::Srgb));
        assert_eq!(state.capture(true), Some(SurfaceRgbTransfer::Srgb));
    }
}
