use std::os::fd::OwnedFd;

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
    /// A caller requiring an input fence cannot be qualified by this helper:
    /// support for the property alone does not establish fence ownership.
    pub(crate) fn from_capabilities(
        acquire_ready: bool,
        buffer_device_compatible: bool,
        atomic_backend: bool,
        in_fence_property: bool,
        out_fence_property: bool,
        require_input_fence: bool,
    ) -> Self {
        if !acquire_ready {
            return Self::Unsupported("acquire_not_ready");
        }
        if !buffer_device_compatible {
            return Self::Unsupported("buffer_device_or_modifier_unproven");
        }
        if !atomic_backend {
            return Self::Unsupported("atomic_backend_unavailable");
        }
        if require_input_fence {
            if !in_fence_property {
                return Self::Unsupported("primary_in_fence_property_missing");
            }
            // A property is not a fence. This published-content path has no
            // owned input FD to transfer to the worker; fail closed.
            return Self::Unsupported("primary_in_fence_payload_missing");
        }

        Self::Qualified {
            in_fence: None,
            release_mode: if out_fence_property {
                DirectReleaseMode::OutFence
            } else {
                DirectReleaseMode::Pageflip
            },
        }
    }
}
