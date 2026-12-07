//! Capability-driven refresh control. A plan selects the mechanism, never
//! a physical opportunity, KMS credit, mode change or timer.
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RefreshControlCapabilities {
    pub connector_vrr: bool,
    pub crtc_vrr: bool,
    pub passive_connector: bool,
    pub passive_crtc: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshControlRequest {
    Fixed,
    Variable,
    /// Never silently emulate an exact rate using a modeset or dummy flips.
    ExactRateMillihz(NonZeroU32),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshControlPlan {
    Fixed,
    PageflipDriven,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshControlRejection {
    ConnectorUnsupported,
    CrtcControlMissing,
    ExactRateUnsupported,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshControlMethod {
    Unavailable,
    PageflipDriven,
}
impl RefreshControlMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::PageflipDriven => "pageflip_driven",
        }
    }
}
/// Runtime qualification of the currently bound output generation. This
/// is separate from policy and from a successful KMS presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableRefreshAvailability {
    Available,
    ConnectorUnsupported,
    CrtcControlMissing,
    GenerationRejected,
}

impl VariableRefreshAvailability {
    pub const fn available(self) -> bool {
        matches!(self, Self::Available)
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::ConnectorUnsupported => "connector_not_vrr_capable",
            Self::CrtcControlMissing => "crtc_vrr_property_missing",
            Self::GenerationRejected => "generation_rejected",
        }
    }
}

impl RefreshControlCapabilities {
    pub const fn variable_availability(
        self,
        generation_rejected: bool,
    ) -> VariableRefreshAvailability {
        if !self.connector_vrr {
            VariableRefreshAvailability::ConnectorUnsupported
        } else if !self.crtc_vrr {
            VariableRefreshAvailability::CrtcControlMissing
        } else if generation_rejected {
            VariableRefreshAvailability::GenerationRejected
        } else {
            VariableRefreshAvailability::Available
        }
    }

    pub const fn variable_supported(self) -> bool {
        self.connector_vrr && self.crtc_vrr
    }
    pub const fn passive_signalling_supported(self) -> bool {
        self.variable_supported() && self.passive_connector && self.passive_crtc
    }
    pub const fn method(self) -> RefreshControlMethod {
        if self.variable_supported() {
            RefreshControlMethod::PageflipDriven
        } else {
            RefreshControlMethod::Unavailable
        }
    }
    pub const fn resolve(
        self,
        request: RefreshControlRequest,
    ) -> Result<RefreshControlPlan, RefreshControlRejection> {
        match request {
            RefreshControlRequest::Fixed => Ok(RefreshControlPlan::Fixed),
            RefreshControlRequest::ExactRateMillihz(_) => {
                Err(RefreshControlRejection::ExactRateUnsupported)
            }
            RefreshControlRequest::Variable if !self.connector_vrr => {
                Err(RefreshControlRejection::ConnectorUnsupported)
            }
            RefreshControlRequest::Variable if !self.crtc_vrr => {
                Err(RefreshControlRejection::CrtcControlMissing)
            }
            RefreshControlRequest::Variable => Ok(RefreshControlPlan::PageflipDriven),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vrr_generation_rejection_does_not_change_hardware_capabilities() {
        let caps = RefreshControlCapabilities {
            connector_vrr: true,
            crtc_vrr: true,
            passive_connector: true,
            passive_crtc: true,
        };
        assert_eq!(
            caps.variable_availability(false),
            VariableRefreshAvailability::Available
        );
        assert_eq!(
            caps.variable_availability(true),
            VariableRefreshAvailability::GenerationRejected
        );
        assert!(caps.passive_signalling_supported());
        assert_eq!(caps.method(), RefreshControlMethod::PageflipDriven);
        assert_eq!(
            RefreshControlCapabilities::default().variable_availability(true),
            VariableRefreshAvailability::ConnectorUnsupported
        );
    }

    #[test]
    fn vrr_control_resolves_all_capability_combinations_without_inventing_exact_rate() {
        for bits in 0..16 {
            let c = RefreshControlCapabilities {
                connector_vrr: bits & 1 != 0,
                crtc_vrr: bits & 2 != 0,
                passive_connector: bits & 4 != 0,
                passive_crtc: bits & 8 != 0,
            };
            assert_eq!(
                c.resolve(RefreshControlRequest::Fixed),
                Ok(RefreshControlPlan::Fixed)
            );
            assert_eq!(
                c.resolve(RefreshControlRequest::Variable),
                if bits & 1 == 0 {
                    Err(RefreshControlRejection::ConnectorUnsupported)
                } else if bits & 2 == 0 {
                    Err(RefreshControlRejection::CrtcControlMissing)
                } else {
                    Ok(RefreshControlPlan::PageflipDriven)
                }
            );
            assert_eq!(c.passive_signalling_supported(), bits == 15);
            assert_eq!(
                c.method() == RefreshControlMethod::PageflipDriven,
                bits & 3 == 3
            );
            for rate in [1, 48_000, 165_000, u32::MAX] {
                assert_eq!(
                    c.resolve(RefreshControlRequest::ExactRateMillihz(
                        NonZeroU32::new(rate).unwrap()
                    )),
                    Err(RefreshControlRejection::ExactRateUnsupported)
                );
            }
        }
    }
}
