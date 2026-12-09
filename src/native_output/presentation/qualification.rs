use std::os::fd::{AsFd, OwnedFd};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectReleaseMode {
    Pageflip,
    OutFence,
}

#[derive(Debug)]
pub(crate) enum DirectSyncReadiness {
    Qualified {
        in_fence: Option<OwnedFd>,
        release_mode: DirectReleaseMode,
    },
    Unsupported(&'static str),
}

impl DirectSyncReadiness {
    /// Classify the synchronization contract before a direct primary submit.
    ///
    /// Published compositor content has already passed acquire readiness, so
    /// the current direct path does not need to manufacture an input fence.
    /// A caller requiring an input fence must use the owned-fence path;
    /// support for the property alone does not establish fence ownership.
    pub(crate) fn from_capabilities(
        acquire_ready: bool,
        buffer_device_compatible: bool,
        atomic_backend: bool,
        in_fence_property: bool,
        out_fence_property: bool,
        require_input_fence: bool,
    ) -> Self {
        Self::from_acquire_fence(
            acquire_ready, buffer_device_compatible, atomic_backend,
            in_fence_property, out_fence_property, require_input_fence, None,
        )
    }

    /// Transfer an actual sync-file, not an eventfd or an unmaterialized
    /// timeline point. This does not authorize scene publication.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_acquire_fence(
        acquire_ready: bool,
        buffer_device_compatible: bool,
        atomic_backend: bool,
        in_fence_property: bool,
        out_fence_property: bool,
        require_input_fence: bool,
        in_fence: Option<OwnedFd>,
    ) -> Self {
        if !acquire_ready && in_fence.is_none() {
            return Self::Unsupported("acquire_not_ready");
        }
        if !buffer_device_compatible {
            return Self::Unsupported("buffer_device_or_modifier_unproven");
        }
        if !atomic_backend {
            return Self::Unsupported("atomic_backend_unavailable");
        }
        if require_input_fence || in_fence.is_some() {
            if !in_fence_property {
                return Self::Unsupported("primary_in_fence_property_missing");
            }
            let Some(fence) = in_fence.as_ref() else {
                return Self::Unsupported("primary_in_fence_payload_missing");
            };
            match oblivion_one::native::sync_file::query_sync_file_info(fence.as_fd()) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return Self::Unsupported("primary_in_fence_invalid"),
            }
        }

        Self::Qualified {
            in_fence,
            release_mode: if out_fence_property {
                DirectReleaseMode::OutFence
            } else {
                DirectReleaseMode::Pageflip
            },
        }
    }
}
