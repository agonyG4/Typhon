# Source Layout

```text
main
  ↓
native_output
  ├─ native bootstrap/runtime
  ├─ native input and shell launch
  ├─ output target, cursor, damage, and scanout
  └─ egl_renderer
       └─ oblivion_one::{compositor,native,render_backend,session}
```

## Boundaries

- `src/native/` is reusable native infrastructure: event-loop helpers,
  explicit-sync watchers, DRM helpers, scheduling, and KMS backends.
- `src/native_output/` is the binary-private native DRM/KMS runtime. It owns
  launch policy, native input, output selection, damage, cursor, scanout, and
  the `NativeRuntime` event loop.
- `src/compositor/` owns Wayland protocol dispatch and compositor state.
- `src/compositor/tests/` and `src/native_output/tests/` are connected white-box
  test trees.
- `src/egl_renderer.rs` is the native EGL/GLES renderer façade. Its child
  modules split short-lived frame orchestration, ordinary scene/output/
  checkpoint state, effect execution and resource pooling, retained lifecycle
  visual ownership (including Lamp and Squash), ordinary image resources,
  damage, dmabuf, geometry, and shader helpers. `scene/` owns scene identity and
  shared command construction, `checkpoint.rs` defines the neutral causal data
  model, and `egl_support/` contains stateless native config/context/presentation
  helpers. `frame/` borrows the persistent scene, lifecycle, effect, and ordinary
  resource owners for one render call; it does not retain frame state. The root
  remains the renderer composition point and native-facing capture/presentation
  lifecycle boundary.
- `src/core/geometry.rs` contains reusable geometry types.

Architecture code must use Rust modules, not `include!()`. The current check verifies connected test modules under src/compositor/tests and src/native_output/tests and forbids physical controller imports of the semantic layer. Other production module connectivity still needs review.
Production files are capped at 1,500 lines, test files at 2,000 lines, and
`mod.rs` facades at 800 lines unless an existing exception is documented in
`bin/check-source-layout`. Only `src/egl_renderer.rs` is exempt today.

The compositor render facade delegates scene geometry, placement, visual stack,
render space, damage planning, decoration projection/raster, and CPU composition
and rasterization to `src/compositor/render/`. The CPU scene renderer retains
ownership of the reusable frame and scene state. Its white-box tests live in
`src/compositor/render/tests/`.

> Status note (2026-12-20, working tree at HEAD ae5a291e): check-source-layout exits 1 with 148 size violations: 101 files using the 1500-line limit, 41 using the 2000-line test limit and 6 module facades. The largest are `src/egl_renderer/tests/effect_replay.rs` (7,605 lines), `src/compositor/state/window_decoration_tests.rs` (6,430 lines), `src/egl_renderer/effects/resources.rs` (6,245 lines), `src/native_output/runtime/cycle/pageflip.rs` (5,305 lines), `src/compositor/tests/data_device.rs` (5,261 lines). This is existing structural debt; the limits are unchanged.

The physical desktop path enters native bootstrap and NativeRuntime. The explicit headless/agent subcommands use src/headless/ instead; neither path silently replaces the other.
