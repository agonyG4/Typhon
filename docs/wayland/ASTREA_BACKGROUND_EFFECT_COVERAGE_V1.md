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

## Version 4: `set_liquid_glass`

`set_liquid_glass(strength)` (since 4, opcode 8) turns the surface's blur into
Liquid Glass. Along the rounded rectangle's rim the final composite reads the
blurred backdrop from further inside, strongest at the edge and with a slight
per-channel spread, like the lip of a convex lens, and adds a thin specular
highlight that follows the edge and is brightest towards a light at the top
left. `strength` is clamped to 0..1; 0 is the plain blur. It needs a rounded
rectangle (a triangle alone is not refracted), combines with `set_blur_level`
and `set_opacity`, is commit-bound, and `clear` resets it. A non-finite
strength is an `invalid_geometry` error. The refraction is evaluated only in
the final composite; the blur passes are unchanged.
