# Control command index

Source inventory from src/control.rs at e18daee2 (2026-12-20). This lists the wire command names, not CLI syntax or evidence of runtime qualification. Dispatch, authorization, argument schema, output capability and session gates remain authoritative. See [control plane](control-plane.md), [CLI](astreactl.md) and [agent runtime](AGENT_RUNTIME.md).

Total: 82 command variants. gpu.memory.pressure is present in the local working tree and is not a release claim.

## agent

| Command | Rust enum variant |
|---|---|
| `agent.status` | `AgentStatus` |
| `agent.allow` | `AgentAllow` |
| `agent.revoke` | `AgentRevoke` |
| `agent.windows` | `AgentWindows` |
| `agent.capture` | `AgentCapture` |
| `agent.click` | `AgentClick` |
| `agent.move` | `AgentMove` |
| `agent.drag` | `AgentDrag` |
| `agent.scroll` | `AgentScroll` |
| `agent.type` | `AgentType` |
| `agent.key` | `AgentKey` |

## animation

| Command | Rust enum variant |
|---|---|
| `animation.config.get` | `AnimationConfigurationGet` |
| `animation.config.set` | `AnimationConfigurationSet` |

## blur

| Command | Rust enum variant |
|---|---|
| `blur.status` | `BlurStatus` |
| `blur.reload` | `BlurReload` |

## corners

| Command | Rust enum variant |
|---|---|
| `corners.get` | `CornersGet` |
| `corners.set` | `CornersSet` |

## cursor

| Command | Rust enum variant |
|---|---|
| `cursor.get` | `CursorGet` |
| `cursor.set-theme` | `CursorSetTheme` |
| `cursor.set-size` | `CursorSetSize` |
| `cursor.set` | `CursorSet` |
| `cursor.reload` | `CursorReload` |

## decoration

| Command | Rust enum variant |
|---|---|
| `decoration.status` | `DecorationStatus` |
| `decoration.set-theme` | `DecorationSetTheme` |
| `decoration.reload` | `DecorationReload` |
| `decoration.list` | `DecorationList` |

## display

| Command | Rust enum variant |
|---|---|
| `display.whitepoint.get` | `DisplayWhitepointGet` |
| `display.whitepoint.set` | `DisplayWhitepointSet` |
| `display.nightshift.get` | `DisplayNightShiftGet` |
| `display.nightshift.set` | `DisplayNightShiftSet` |
| `display.saturation.get` | `DisplaySaturationGet` |
| `display.saturation.set` | `DisplaySaturationSet` |
| `display.vrr.get` | `DisplayVrrGet` |
| `display.vrr.set` | `DisplayVrrSet` |
| `display.power.get` | `DisplayPowerGet` |
| `display.power.set` | `DisplayPowerSet` |

## effects

| Command | Rust enum variant |
|---|---|
| `effects.reload` | `EffectsReload` |
| `effects.planner.set` | `EffectsPlannerSet` |
| `effects.retained` | `EffectsRetained` |
| `effects.passes` | `EffectsPasses` |

## gpu

| Command | Rust enum variant |
|---|---|
| `gpu.memory.pressure` | `GpuMemoryPressure` |

## keyboard

| Command | Rust enum variant |
|---|---|
| `keyboard.layout.get` | `KeyboardLayoutGet` |
| `keyboard.layout.next` | `KeyboardLayoutNext` |
| `keyboard.layout.previous` | `KeyboardLayoutPrevious` |
| `keyboard.layout.set` | `KeyboardLayoutSet` |
| `keyboard.config.get` | `KeyboardConfigurationGet` |
| `keyboard.config.set` | `KeyboardConfigurationSet` |

## material

| Command | Rust enum variant |
|---|---|
| `material.config.get` | `MaterialConfigurationGet` |
| `material.config.set` | `MaterialConfigurationSet` |
| `material.program.catalog.get` | `MaterialProgramCatalogGet` |
| `material.program.get` | `MaterialProgramGet` |
| `material.program.set` | `MaterialProgramSet` |
| `material.program.state.get` | `MaterialProgramStateGet` |
| `material.program.describe` | `MaterialProgramDescribe` |
| `material.program.parameters.set` | `MaterialProgramParametersSet` |

## outputs

| Command | Rust enum variant |
|---|---|
| `outputs.configure` | `OutputsConfigure` |
| `outputs.configure.confirm` | `OutputsConfigureConfirm` |
| `outputs.configure.revert` | `OutputsConfigureRevert` |

## pointer

| Command | Rust enum variant |
|---|---|
| `pointer.config.get` | `PointerConfigurationGet` |
| `pointer.config.set` | `PointerConfigurationSet` |

## presentation

| Command | Rust enum variant |
|---|---|
| `presentation.policy.get` | `PresentationPolicyGet` |
| `presentation.policy.set` | `PresentationPolicySet` |
| `presentation.trace.start` | `PresentationTraceStart` |
| `presentation.trace.stop` | `PresentationTraceStop` |

## shortcuts

| Command | Rust enum variant |
|---|---|
| `shortcuts.get` | `ShortcutsGet` |
| `shortcuts.set` | `ShortcutsSet` |
| `shortcuts.reset` | `ShortcutsReset` |
| `shortcuts.record` | `ShortcutsRecord` |
| `shortcuts.custom.set` | `ShortcutsCustomSet` |
| `shortcuts.custom.remove` | `ShortcutsCustomRemove` |

## snapshots

| Command | Rust enum variant |
|---|---|
| `status` | `Status` |
| `version` | `Version` |
| `doctor` | `Doctor` |
| `outputs` | `Outputs` |
| `windows` | `Windows` |
| `active-window` | `ActiveWindow` |
| `performance` | `Performance` |

## wallframe

| Command | Rust enum variant |
|---|---|
| `wallframe.snapshot` | `WallframeSnapshot` |

## wallpaper

| Command | Rust enum variant |
|---|---|
| `wallpaper.color.set` | `WallpaperColorSet` |

## window

| Command | Rust enum variant |
|---|---|
| `window.shadow.get` | `WindowShadowGet` |
| `window.shadow.set` | `WindowShadowSet` |
| `window.activate` | `WindowActivate` |
| `window.minimize` | `WindowMinimize` |
| `window.restore` | `WindowRestore` |
| `window.close` | `WindowClose` |
| `window.decoration-policy.set` | `WindowDecorationPolicySet` |
| `window.move` | `WindowMove` |

## windows

| Command | Rust enum variant |
|---|---|
| `windows.rouse` | `WindowsRouse` |
