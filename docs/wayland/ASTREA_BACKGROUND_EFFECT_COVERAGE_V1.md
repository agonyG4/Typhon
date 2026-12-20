# Astrea background-effect analytic coverage

`ext-background-effect-v1` remains the public, interoperable request for
background blur. Its committed `wl_region` is integer and rectangular. It is the
authoritative upper bound for effect work and visible output, including damage,
backdrop capture, blur processing, and coarse scissoring.

`astrea_background_effect_coverage_v1` is a private, authenticated Astrea
refinement of that request. It does not change the public protocol or its
behavior for ordinary clients. A coverage object belongs to one same-client
`wl_surface`; the existing Astrea shell authorization is required to create
and mutate it. The v1 shape is bounded to an optional rounded rectangle and an
optional triangle. The renderer evaluates their union; there is no arbitrary
path, alpha texture, GPU handle, or unbounded primitive list.

Coverage requests are pending surface state. Ordinary commits publish them;
synchronized subsurface commits cache them and publish them with the parent
transaction. `clear()` and destroying the coverage object queue removal for the
next associated surface commit. Stored coverage is visually inert without a
committed public client blur request. Automatic and rule-assigned blur never
consume the sidecar.

At effect-scene resolution, the committed surface-local logical coordinates
are translated once by the active scene's raw `wl_surface` origin into
output-local logical coordinates. `EffectRegion` remains the coarse work and
damage authority. `EffectCoverage` refines final visual coverage only, so
coverage cannot reveal blur outside the public committed region or alter
capture allocation and blur kernels.

The effect graph processes an opaque result as usual. Only the final composite
evaluates signed-distance coverage and its derivative-based antialiasing, then
scales premultiplied RGBA by the coverage before source-over blending. No mask
texture, extra capture, or extra blur pass is needed. Without analytic
coverage, the existing graph, blend choice, and rendered behavior are
preserved.

## Version 3: `set_blur_level`

`set_blur_level(level)` (since 3, opcode 7) lets one surface blur with a fixed
Dual Kawase depth of 1 to 6 levels instead of the global material, so a
surface such as a context menu can blur wider without changing the blur of
every other surface. Level 0 follows the material; above 6 is an
`invalid_geometry` error. It is commit-bound like the shape and opacity, only
applies while a rounded rectangle or triangle is set, and `clear` resets it.
The depth reuses the Launchpad blur programs (blur 0.8 at the requested number
of passes), so it is a plain blur: the material's saturation and noise do not
apply to it.

## Version 4: `set_blur_kind`

`set_blur_kind(kind)` (since 4, opcode 8) chooses the algorithm of the fixed
blur that `set_blur_level` selects: `kawase` (0, the default) or `gaussian`
(1). A Gaussian blur of level `n` has the standard deviation of the Kawase blur
of that level (blur 0.8 at `n` passes, about 9 px at level 2 and 16 px at level
3), so switching kind changes how the blur looks, not how far it reaches. Like
the Kawase preset it is a plain blur: the material's saturation and noise do
not apply. The kind has no effect while the level is 0, which follows the
material. It is commit-bound, applies only while a rounded rectangle or
triangle is set, and `clear` resets it to `kawase`. An unknown kind is an
`invalid_blur_kind` error (code 3, since 4).

The Gaussian preset is a separable kernel over a texture reduced by 2x2 steps
until the kernel fits one pass, so its cost grows with the area blurred and
only logarithmically with the radius.
