use super::*;

pub(super) fn cursor_failure(
    id: u64,
    error: oblivion_one::cursor_manager::CursorManagerError,
) -> ControlResponse {
    let code = if matches!(
        error,
        oblivion_one::cursor_manager::CursorManagerError::ResourceBusy
            | oblivion_one::cursor_manager::CursorManagerError::PersistenceBusy
            | oblivion_one::cursor_manager::CursorManagerError::WorkerUnavailable
    ) {
        ControlErrorCode::Internal
    } else {
        ControlErrorCode::InvalidArgument
    };
    ControlResponse::failure(
        id,
        ControlError::new(code, "cursor command failed").with_detail(error.detail()),
    )
}

pub(super) fn map_cursor_io_error(
    error: CursorIoError,
) -> oblivion_one::cursor_manager::CursorManagerError {
    match error {
        CursorIoError::Load(error) => match error {
            oblivion_one::cursor_theme::CursorThemeLoadError::ThemeNotFound => {
                oblivion_one::cursor_manager::CursorManagerError::ThemeNotFound
            }
            oblivion_one::cursor_theme::CursorThemeLoadError::RequiredPointerMissing => {
                oblivion_one::cursor_manager::CursorManagerError::RequiredPointerMissing
            }
            oblivion_one::cursor_theme::CursorThemeLoadError::CursorFileReadFailed => {
                oblivion_one::cursor_manager::CursorManagerError::CursorFileReadFailed
            }
            oblivion_one::cursor_theme::CursorThemeLoadError::CursorFileInvalid
            | oblivion_one::cursor_theme::CursorThemeLoadError::CursorFileTooLarge
            | oblivion_one::cursor_theme::CursorThemeLoadError::FrameBoundsExceeded => {
                oblivion_one::cursor_manager::CursorManagerError::CursorFileInvalid
            }
        },
        CursorIoError::Persistence(error) => match error {
            oblivion_one::cursor_persistence::CursorPersistenceError::Missing => {
                oblivion_one::cursor_manager::CursorManagerError::ConfigMissing
            }
            oblivion_one::cursor_persistence::CursorPersistenceError::Invalid => {
                oblivion_one::cursor_manager::CursorManagerError::ConfigInvalid
            }
            oblivion_one::cursor_persistence::CursorPersistenceError::Insecure => {
                oblivion_one::cursor_manager::CursorManagerError::ConfigInsecure
            }
            oblivion_one::cursor_persistence::CursorPersistenceError::WriteFailed => {
                oblivion_one::cursor_manager::CursorManagerError::ConfigWriteFailed
            }
            oblivion_one::cursor_persistence::CursorPersistenceError::Busy => {
                oblivion_one::cursor_manager::CursorManagerError::PersistenceBusy
            }
        },
        CursorIoError::WorkerPanicked | CursorIoError::WorkerUnavailable => {
            oblivion_one::cursor_manager::CursorManagerError::WorkerUnavailable
        }
    }
}

pub(super) fn cursor_argument_failure(id: u64) -> ControlResponse {
    ControlResponse::failure(
        id,
        ControlError::new(
            ControlErrorCode::InvalidArgument,
            "invalid cursor arguments",
        )
        .with_detail("invalid_cursor_arguments"),
    )
}

pub(super) fn keyboard_layout_argument_failure(id: u64) -> ControlResponse {
    ControlResponse::failure(
        id,
        ControlError::new(
            ControlErrorCode::InvalidArgument,
            "invalid keyboard layout arguments",
        )
        .with_detail("invalid_keyboard_layout_arguments"),
    )
}

pub(super) fn material_snapshot_response(
    id: u64,
    snapshot: oblivion_one::material::MaterialSnapshot,
) -> ControlResponse {
    match serde_json::to_value(snapshot) {
        Ok(result) => ControlResponse::success(id, result),
        Err(_) => ControlResponse::failure(
            id,
            ControlError::new(ControlErrorCode::Internal, "material snapshot failed"),
        ),
    }
}

pub(super) fn material_program_catalog_response(
    id: u64,
    snapshot: oblivion_one::material_program::MaterialProgramCatalogSnapshot,
) -> ControlResponse {
    match serde_json::to_value(snapshot) {
        Ok(result) => ControlResponse::success(id, result),
        Err(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "material program catalog snapshot failed",
            ),
        ),
    }
}

pub(super) fn material_program_selection_response(
    id: u64,
    snapshot: oblivion_one::material_program::MaterialProgramSelectionSnapshot,
) -> ControlResponse {
    match serde_json::to_value(snapshot) {
        Ok(result) => ControlResponse::success(id, result),
        Err(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "material program selection snapshot failed",
            ),
        ),
    }
}

pub(super) fn material_program_parameter_set_failure_response(
    id: u64,
    error: oblivion_one::material_program::MaterialProgramParameterMutationError,
) -> ControlResponse {
    use oblivion_one::material_program::MaterialProgramParameterMutationError as Error;

    match error {
        Error::InvalidConfiguration
        | Error::UnknownProgram
        | Error::Unqualified
        | Error::UnknownParameter
        | Error::InvalidParameterValue => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::InvalidArgument,
                "material program parameter configuration is invalid",
            ),
        ),
        Error::StaleSchema => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::InvalidArgument,
                "material program parameter schema is stale",
            )
            .with_detail("stale_material_program_schema"),
        ),
        Error::GenerationExhausted | Error::Persistence(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "material program parameter configuration was not saved",
            ),
        ),
    }
}

pub(super) fn material_program_set_failure_response(
    id: u64,
    error: oblivion_one::compositor::MaterialProgramSetError,
) -> ControlResponse {
    match error {
        oblivion_one::compositor::MaterialProgramSetError::InvalidConfiguration
        | oblivion_one::compositor::MaterialProgramSetError::UnknownProgram
        | oblivion_one::compositor::MaterialProgramSetError::Unqualified => {
            ControlResponse::failure(
                id,
                ControlError::new(
                    ControlErrorCode::InvalidArgument,
                    "requested material program is invalid or unqualified",
                ),
            )
        }
        error @ oblivion_one::compositor::MaterialProgramSetError::Persistence(_) => {
            ControlResponse::failure(
                id,
                ControlError::new(
                    ControlErrorCode::Internal,
                    "material program configuration was not saved",
                )
                .with_detail(error.to_string()),
            )
        }
    }
}

pub(super) fn material_set_failure_response(id: u64, error: MaterialSetError) -> ControlResponse {
    match error {
        MaterialSetError::Invalid => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::InvalidArgument,
                "invalid material configuration",
            ),
        ),
        MaterialSetError::UnsupportedCapability(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::InvalidArgument,
                "material override is unsupported by the active renderer",
            ),
        ),
        error @ MaterialSetError::Persistence(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "material configuration was not saved",
            )
            .with_detail(error.to_string()),
        ),
    }
}

pub(super) fn keyboard_layout_failure(
    id: u64,
    error: oblivion_one::compositor::KeyboardLayoutControlError,
) -> ControlResponse {
    match error {
        oblivion_one::compositor::KeyboardLayoutControlError::InvalidIndex { index, count } => {
            ControlResponse::failure(
                id,
                ControlError::new(
                    ControlErrorCode::InvalidArgument,
                    format!("keyboard layout index {index} is out of range for {count} layouts"),
                )
                .with_detail("invalid_keyboard_layout_index"),
            )
        }
        oblivion_one::compositor::KeyboardLayoutControlError::Unavailable(_) => {
            ControlResponse::failure(
                id,
                ControlError::new(ControlErrorCode::Internal, "keyboard state unavailable")
                    .with_detail("keyboard_state_unavailable"),
            )
        }
        oblivion_one::compositor::KeyboardLayoutControlError::Internal(message) => {
            ControlResponse::failure(id, ControlError::new(ControlErrorCode::Internal, message))
        }
    }
}

pub(super) fn cursor_snapshot_response(runtime: &NativeRuntime, id: u64) -> ControlResponse {
    match serde_json::to_value(runtime.cursor_snapshot()) {
        Ok(snapshot) => ControlResponse::success(id, snapshot),
        Err(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "cursor snapshot serialization failed",
            )
            .with_detail("cursor_snapshot_internal"),
        ),
    }
}
