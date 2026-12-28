# Typhon documentation

Start here for the current implementation. Source, protocol XML, parser defaults and runtime diagnostics take precedence over historical studies. Qualification is specific to the tested checkout, driver and feature combination.

| Topic | Entry point |
| --- | --- |
| Architecture and authority | [Architecture](ARCHITECTURE.md), [source layout](SOURCE_LAYOUT.md) |
| Native startup, defaults and limitations | [Native session](NATIVE_SESSION.md), [known issues](KNOWN_ISSUES.md) |
| Agent workspaces and access | [Agent runtime](AGENT_RUNTIME.md) |
| Control and CLI | [Control plane](control-plane.md), [astreactl](astreactl.md), [wire command index](CONTROL_COMMAND_INDEX.md) |
| Effects, materials and Liquid Glass | [Effects](EFFECTS.md), [coverage protocol](wayland/ASTREA_BACKGROUND_EFFECT_COVERAGE_V1.md) |
| KMS, pacing and buffer ownership | [KMS worker](kms-worker-p9.md), [direct scanout audit](direct-scanout-audit.md), [presentation modes](wayland/PRESENTATION_MODES_V1.md), [frame pacing](wayland/FRAME_PACING_V1.md), [client buffer release](client-buffer-release.md) |
| Protocol capabilities and trust | [Toplevel v5](astrea-toplevel-protocol.md), [Compliance matrix](wayland/CORE_COMPLIANCE_MATRIX.md), [source manifest](wayland/PROTOCOL_SOURCE_MANIFEST.md), [privileged protocols](wayland/PRIVILEGED_PROTOCOLS.md) |
| Input and cursor | [Cursor control](cursor-control.md), [cursor responsiveness](cursor-responsiveness-architecture.md), [controller C1](controller-core-c1.md), [controller C2](controller-semantic-c2.md) |
| XWayland and capture | [XWayland](XWAYLAND.md), [modern profile](xwayland-modern-profile.md), [screen capture](screen-capture.md) |
| Wallpaper and resources | [Native wallpaper host](native-wallpaper-host.md), [GPU efficiency](gpu-efficiency.md) |
| Qualification | [Effects](EFFECTS_QUALIFICATION.md), [presentation](presentation-qualification.md), [XWayland interop](XWAYLAND_INTEROP_QUALIFICATION.md) |

## Documentation policy

Keep architecture ownership and invariants here; protocol XML and implementation define the exact wire contract. Record defaults in NATIVE_SESSION and use the project README for a short overview. Distinguish configured, available, active and hardware-qualified features. Compilation, deterministic tests and acceptance of an asynchronous request do not establish physical presentation.

The [September architecture study](TYPHON_DOCUMENTATION_ARCHITECTURE_STUDY.md), dated plans and qualification reports remain historical evidence. Update current contracts alongside code changes and relevant cross-repository notes in the shared Astrea-Architecture vault. The vault is a navigation layer, not a replacement for this repository's source.

## Complete inventory and review

See [documentation catalog](DOCUMENTATION_CATALOG.md) for every Markdown document, including historical plans and specifications. See [2026-12-20 review](DOCUMENTATION_REVIEW_2026-12-20.md) for the verification boundary and remaining gaps.
