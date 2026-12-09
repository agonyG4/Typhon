use std::{
    io, mem,
    os::fd::{AsRawFd, BorrowedFd, RawFd},
    slice,
};

use super::{
    AtomicCommitFlags, AtomicKmsError, AtomicKmsErrorKind, AtomicSubmission, BlobId, DrmProperty,
    DrmPropertyEnum, ModeBlobIo, PropertyId, SerializedAtomicRequest,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AsyncPageFlipCapabilities {
    pub legacy: bool,
    pub atomic: bool,
}

impl AsyncPageFlipCapabilities {
    pub const fn from_capability_values(legacy: u64, atomic: u64) -> Self {
        Self {
            legacy: legacy != 0,
            atomic: atomic != 0,
        }
    }
}

pub fn query_async_page_flip_capabilities(
    fd: BorrowedFd<'_>,
) -> Result<AsyncPageFlipCapabilities, AtomicKmsError> {
    let legacy = drm_ffi::get_capability(fd, u64::from(drm_sys::DRM_CAP_ASYNC_PAGE_FLIP)).map_err(
        |error| {
            classify_io_error(
                error,
                AtomicKmsErrorKind::Unsupported,
                "query legacy async page-flip capability",
            )
        },
    )?;
    let atomic = drm_ffi::get_capability(fd, u64::from(drm_sys::DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP))
        .map_err(|error| {
            classify_io_error(
                error,
                AtomicKmsErrorKind::Unsupported,
                "query atomic async page-flip capability",
            )
        })?;
    Ok(AsyncPageFlipCapabilities::from_capability_values(
        legacy.value,
        atomic.value,
    ))
}

pub fn enable_atomic_client_capability(fd: BorrowedFd<'_>) -> Result<(), AtomicKmsError> {
    drm_ffi::set_capability(fd, u64::from(drm_sys::DRM_CLIENT_CAP_ATOMIC), true)
        .map(|_| ())
        .map_err(|error| {
            classify_io_error(
                error,
                AtomicKmsErrorKind::Unsupported,
                "enable atomic client capability",
            )
        })
}

pub fn enable_universal_planes_client_capability(fd: BorrowedFd<'_>) -> Result<(), AtomicKmsError> {
    drm_ffi::set_capability(
        fd,
        u64::from(drm_sys::DRM_CLIENT_CAP_UNIVERSAL_PLANES),
        true,
    )
    .map(|_| ())
    .map_err(|error| {
        classify_io_error(
            error,
            AtomicKmsErrorKind::Unsupported,
            "enable universal planes client capability",
        )
    })
}

pub fn disable_atomic_client_capability(fd: BorrowedFd<'_>) {
    let _ = drm_ffi::set_capability(fd, u64::from(drm_sys::DRM_CLIENT_CAP_ATOMIC), false);
}

pub fn object_properties(
    fd: BorrowedFd<'_>,
    object_id: u32,
    object_type: u32,
) -> Result<Vec<DrmProperty>, AtomicKmsError> {
    let mut ids = Vec::new();
    let mut values = Vec::new();
    drm_ffi::mode::get_properties(
        fd,
        object_id,
        object_type,
        Some(&mut ids),
        Some(&mut values),
    )
    .map_err(|error| {
        classify_io_error(
            error,
            AtomicKmsErrorKind::MissingObject,
            "query object properties",
        )
    })?;
    if ids.len() != values.len() {
        return Err(AtomicKmsError::new(
            AtomicKmsErrorKind::MissingProperty,
            format!(
                "object {object_id} returned {} property IDs but {} values",
                ids.len(),
                values.len()
            ),
        ));
    }
    ids.into_iter()
        .zip(values)
        .map(|(id, value)| {
            let (property, property_values, property_enums) = query_property_for_object_with(
                object_id,
                object_type,
                id,
                |property_id, property_values, property_enums| {
                    drm_ffi::mode::get_property(
                        fd,
                        property_id,
                        Some(property_values),
                        Some(property_enums),
                    )
                },
            )?;
            let id = PropertyId::new(id).ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingProperty,
                    format!(
                        "DRM returned property ID zero; object_id={object_id} object_type={object_type} property_id=0"
                    ),
                )
            })?;
            Ok(DrmProperty::with_metadata(
                id,
                drm_property_name(&property.name),
                value,
                property_values,
                property_enums
                    .iter()
                    .map(|entry| DrmPropertyEnum {
                        value: entry.value,
                        name: drm_property_name(&entry.name),
                    })
                    .collect(),
            ))
        })
        .collect()
}

fn query_property_for_object_with(
    object_id: u32,
    object_type: u32,
    property_id: u32,
    query: impl FnOnce(
        u32,
        &mut Vec<u64>,
        &mut Vec<drm_sys::drm_mode_property_enum>,
    ) -> io::Result<drm_sys::drm_mode_get_property>,
) -> Result<
    (
        drm_sys::drm_mode_get_property,
        Vec<u64>,
        Vec<drm_sys::drm_mode_property_enum>,
    ),
    AtomicKmsError,
> {
    let mut property_values = Vec::new();
    let mut property_enums = Vec::new();
    let property =
        query(property_id, &mut property_values, &mut property_enums).map_err(|error| {
            let mut error = classify_io_error(
                error,
                AtomicKmsErrorKind::MissingProperty,
                "query property metadata",
            );
            error.detail.push_str(&format!(
                "; object_id={object_id} object_type={object_type} property_id={property_id}"
            ));
            error
        })?;
    Ok((property, property_values, property_enums))
}

pub fn property_blob(fd: BorrowedFd<'_>, blob_id: u32) -> Result<Vec<u8>, AtomicKmsError> {
    if blob_id == 0 {
        return Err(AtomicKmsError::new(
            AtomicKmsErrorKind::MalformedPropertyBlob,
            "DRM property blob ID is zero",
        ));
    }
    let mut bytes = Vec::new();
    drm_ffi::mode::get_property_blob(fd, blob_id, Some(&mut bytes)).map_err(|error| {
        classify_io_error(
            error,
            AtomicKmsErrorKind::MalformedPropertyBlob,
            "read DRM property blob",
        )
    })?;
    Ok(bytes)
}

fn drm_property_name(name: &[libc::c_char]) -> String {
    let bytes = name
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| *byte as u8)
        .collect::<Vec<_>>();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[derive(Debug, Clone, Copy)]
pub struct DrmModeBlobIo {
    fd: RawFd,
}

impl DrmModeBlobIo {
    pub const fn new(fd: RawFd) -> Self {
        Self { fd }
    }

    fn fd(&self) -> BorrowedFd<'_> {
        unsafe { BorrowedFd::borrow_raw(self.fd) }
    }
}

impl ModeBlobIo for DrmModeBlobIo {
    fn create_mode_blob(
        &self,
        mode: &drm_sys::drm_mode_modeinfo,
    ) -> Result<BlobId, AtomicKmsError> {
        let mut mode = *mode;
        let bytes = unsafe {
            slice::from_raw_parts_mut(
                (&mut mode as *mut drm_sys::drm_mode_modeinfo).cast::<u8>(),
                mem::size_of::<drm_sys::drm_mode_modeinfo>(),
            )
        };
        let blob = drm_ffi::mode::create_property_blob(self.fd(), bytes).map_err(|error| {
            classify_io_error(error, AtomicKmsErrorKind::BlobCreation, "create mode blob")
        })?;
        BlobId::new(blob.blob_id).ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::BlobCreation,
                "DRM returned mode blob ID zero",
            )
        })
    }

    fn destroy_mode_blob(&self, blob: BlobId) -> Result<(), AtomicKmsError> {
        drm_ffi::mode::destroy_property_blob(self.fd(), blob.get())
            .map(|_| ())
            .map_err(|error| classify_io_error(error, AtomicKmsErrorKind::Io, "destroy mode blob"))
    }
}

pub fn submit_atomic(
    fd: BorrowedFd<'_>,
    submission: &AtomicSubmission,
    error_kind: AtomicKmsErrorKind,
    operation: &'static str,
) -> Result<(), AtomicKmsError> {
    let mut serialized = submission.request.serialize_inline();
    submit_atomic_arrays(
        fd,
        &mut serialized.objects,
        &mut serialized.property_counts,
        &mut serialized.properties,
        &mut serialized.values,
        submission.flags,
        submission.user_data,
        error_kind,
        operation,
    )
}

pub fn submit_serialized_atomic(
    fd: BorrowedFd<'_>,
    mut request: SerializedAtomicRequest,
    flags: AtomicCommitFlags,
    user_data: u64,
    error_kind: AtomicKmsErrorKind,
    operation: &'static str,
) -> Result<(), AtomicKmsError> {
    submit_atomic_arrays(
        fd,
        &mut request.objects,
        &mut request.property_counts,
        &mut request.properties,
        &mut request.values,
        flags,
        user_data,
        error_kind,
        operation,
    )
}

#[allow(clippy::too_many_arguments)]
fn submit_atomic_arrays(
    fd: BorrowedFd<'_>,
    objects: &mut [u32],
    property_counts: &mut [u32],
    properties: &mut [u32],
    values: &mut [u64],
    flags: AtomicCommitFlags,
    user_data: u64,
    error_kind: AtomicKmsErrorKind,
    operation: &'static str,
) -> Result<(), AtomicKmsError> {
    if objects.len() != property_counts.len()
        || properties.len() != values.len()
        || property_counts
            .iter()
            .try_fold(0usize, |total, count| total.checked_add(*count as usize))
            != Some(properties.len())
    {
        return Err(AtomicKmsError::new(
            AtomicKmsErrorKind::DuplicateAssignment,
            format!("{operation}: malformed serialized atomic request"),
        ));
    }
    let mut atomic = drm_sys::drm_mode_atomic {
        flags: flags.bits(),
        count_objs: u32::try_from(objects.len()).map_err(|_| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::DuplicateAssignment,
                "too many atomic objects",
            )
        })?,
        objs_ptr: objects.as_mut_ptr() as u64,
        count_props_ptr: property_counts.as_mut_ptr() as u64,
        props_ptr: properties.as_mut_ptr() as u64,
        prop_values_ptr: values.as_mut_ptr() as u64,
        reserved: 0,
        user_data,
    };
    let result = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            drm_iowr::<drm_sys::drm_mode_atomic>(0xBC),
            &mut atomic,
        )
    };
    if result < 0 {
        let mut error = classify_io_error(io::Error::last_os_error(), error_kind, operation);
        error.detail.push_str(&format!(
            "; flags={:#x} objects={:?} property_counts={:?} properties={:?} values={:?} user_data={user_data}",
            flags.bits(),
            objects,
            property_counts,
            properties,
            values,
        ));
        Err(error)
    } else {
        Ok(())
    }
}

fn classify_io_error(
    error: io::Error,
    default_kind: AtomicKmsErrorKind,
    operation: &'static str,
) -> AtomicKmsError {
    let kind = match error.raw_os_error() {
        Some(libc::EBUSY) => AtomicKmsErrorKind::Busy,
        Some(libc::EACCES) | Some(libc::EPERM) => AtomicKmsErrorKind::PermissionOrSession,
        Some(libc::ENODEV) | Some(libc::EIO) => AtomicKmsErrorKind::DeviceLost,
        _ => default_kind,
    };
    AtomicKmsError::new(kind, format!("{operation} failed: {error}"))
        .with_errno(error.raw_os_error())
}

const fn drm_iowr<T>(number: u8) -> libc::c_ulong {
    const IOC_NRBITS: u32 = 8;
    const IOC_TYPEBITS: u32 = 8;
    const IOC_SIZEBITS: u32 = 14;
    const IOC_NRSHIFT: u32 = 0;
    const IOC_TYPESHIFT: u32 = IOC_NRSHIFT + IOC_NRBITS;
    const IOC_SIZESHIFT: u32 = IOC_TYPESHIFT + IOC_TYPEBITS;
    const IOC_DIRSHIFT: u32 = IOC_SIZESHIFT + IOC_SIZEBITS;
    const IOC_WRITE: u32 = 1;
    const IOC_READ: u32 = 2;
    (((IOC_READ | IOC_WRITE) << IOC_DIRSHIFT)
        | ((b'd' as u32) << IOC_TYPESHIFT)
        | ((number as u32) << IOC_NRSHIFT)
        | ((mem::size_of::<T>() as u32) << IOC_SIZESHIFT)) as libc::c_ulong
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_metadata_query_supplies_storage_for_values_and_enums() {
        let (property, values, enums) = query_property_for_object_with(
            41,
            drm_sys::DRM_MODE_OBJECT_PLANE,
            73,
            |property_id,
             values: &mut Vec<u64>,
             enums: &mut Vec<drm_sys::drm_mode_property_enum>| {
                assert_eq!(property_id, 73);
                values.extend([0, 1]);
                enums.push(drm_sys::drm_mode_property_enum::default());
                Ok(drm_sys::drm_mode_get_property {
                    prop_id: property_id,
                    count_values: 2,
                    count_enum_blobs: 1,
                    ..Default::default()
                })
            },
        )
        .unwrap();

        assert_eq!(property.count_values, 2);
        assert_eq!(property.count_enum_blobs, 1);
        assert_eq!(values, vec![0, 1]);
        assert_eq!(enums.len(), 1);
    }

    #[test]
    fn property_metadata_error_keeps_classification_and_object_identity() {
        let error = query_property_for_object_with(
            41,
            drm_sys::DRM_MODE_OBJECT_PLANE,
            73,
            |_property_id,
             _values: &mut Vec<u64>,
             _enums: &mut Vec<drm_sys::drm_mode_property_enum>| {
                Err(io::Error::from_raw_os_error(libc::EACCES))
            },
        )
        .unwrap_err();

        assert_eq!(error.kind, AtomicKmsErrorKind::PermissionOrSession);
        assert!(error.detail.contains("object_id=41"));
        assert!(
            error
                .detail
                .contains(&format!("object_type={}", drm_sys::DRM_MODE_OBJECT_PLANE))
        );
        assert!(error.detail.contains("property_id=73"));
    }

    #[test]
    fn test_only_error_preserves_kernel_errno() {
        for errno in [
            libc::EINVAL,
            libc::EBUSY,
            libc::EAGAIN,
            libc::EPERM,
            libc::ENOMEM,
        ] {
            let error = classify_io_error(
                io::Error::from_raw_os_error(errno),
                AtomicKmsErrorKind::TestOnlyRejected,
                "test",
            );
            assert_eq!(error.raw_os_error(), Some(errno));
        }
        assert_eq!(
            AtomicKmsError::new(AtomicKmsErrorKind::TestOnlyRejected, "synthetic").raw_os_error(),
            None
        );
    }

    #[test]
    fn errno_classification_distinguishes_busy_permission_and_device_loss() {
        for errno in [libc::EACCES, libc::EPERM] {
            assert_eq!(
                classify_io_error(
                    io::Error::from_raw_os_error(errno),
                    AtomicKmsErrorKind::FlipRejected,
                    "test",
                )
                .kind,
                AtomicKmsErrorKind::PermissionOrSession
            );
        }
        for errno in [libc::ENODEV, libc::EIO] {
            assert_eq!(
                classify_io_error(
                    io::Error::from_raw_os_error(errno),
                    AtomicKmsErrorKind::FlipRejected,
                    "test",
                )
                .kind,
                AtomicKmsErrorKind::DeviceLost
            );
        }
        assert_eq!(
            classify_io_error(
                io::Error::from_raw_os_error(libc::EBUSY),
                AtomicKmsErrorKind::FlipRejected,
                "test",
            )
            .kind,
            AtomicKmsErrorKind::Busy
        );
    }
}
