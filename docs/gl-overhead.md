# GL overhead — first pass (2026-11-30)

Baseline from the running pre-change release: cumulative compositor CPU
render p50 1000 us, p95 2000 us, mean 1104 us over 243212 samples.
Not a controlled workload. Earlier NVIDIA microbench in
kwin-optimization-study.md measured FBO switches at ~4.1 us and program
switches at ~1.2 us; these are historical measurements, not new results.

The renderer already deduplicates glUseProgram and consecutive texture
and uniform state within scene batches. The shared precomputed backdrop
Kawase chain uses a scratch FBO and explicitly establishes every pass's
draw state. Intermediate restores of the ordinary composition FBO and
scene program are unnecessary. Defer the restore to the chain boundary,
including returned errors; ordinary standalone graph passes keep their
existing restoration contract. Texture leases, attachment/completeness
checks, dither restoration and draw ordering remain unchanged.
For N blur stages, removes N-1 scene-state restores and N-1 intervening
scratch-to-composition-to-scratch transitions (the actual driver cost
depends on the current state). No pixel or CPU benchmark claim yet.

Previous reactor/DRM changes saved in
/tmp/typhon-parked-before-gl.patch. Defer build and regression execution
for this GL change to the combined reactor/GL qualification, as requested.


## Scoped program authority

The sequential backdrop chain now selects its program only when the
actual GL program handle changes, independent of the optional loader-level
dedup wrapper. The boundary enum makes standalone restoration versus
shared-chain state mutually exclusive. No cache crosses graph, frame
or context boundaries. Texture allocation/release, scratch attachments,
quad setup and query timing are not program mutations. A synthetic
8-stage sequence with three distinct consecutive program groups selects
3 programs instead of 8 before the loader; real shader variants and
the already-enabled loader dedup determine the marginal driver savings.
Extend the real-GLES backdrop restoration regression to assert the
ordinary scene program as well as read/draw FBO, viewport and blend.
Tests and compilation deliberately deferred until combined qualification.


## Remaining implementation

Within the full-target shared Kawase chain, establish blend disable,
scissor disable, texture unit zero and quad VAO once. Unbind the VAO
at the outer boundary (also on returned errors). Texture bindings,
scratch FBO attachment/completeness validation and per-pass dither
guards are retained: texture realization can change bindings and
framebuffer attachment changes are real dependencies.
Cache only the uniforms of the currently selected program within this
chain, comparing exact float bits; program changes invalidate the
entire uniform proof. Skip lookup as well as upload when unchanged.
Standalone passes still establish all their state.

For fullscreen effect damage, merge disjoint rectangles only when
they share a complete edge with identical perpendicular extents.
This preserves exact coverage and avoids double blending. Limit
coalescing to at most 16 rectangles; no change to shader or render
graph dependencies. Do not fuse distinct Kawase sampling stages.
Add deterministic uniform-state and scissor-coverage regressions.
No build/test/benchmark until combined reactor and GL qualification.


## Combined reactor / GL qualification (2026-12-01)

Source HEAD e35bb0a9 plus the working tree changes. Aether target:
cargo check --lib --bin oblivion-one --features vulkan-yuv and test
build passed. 656 distinct tests passed (671 successful invocations
across overlapping filters); one existing diagnostic failure.
Executor 130/130, effect replay 42/43, precomputed_ 17/17 both with
normal loader deduplication and TYPHON_GL_DEDUP=off. The only failure
is terminal_boundary_rgba16f_noise_free_matrix_and_legacy_noise_attribution.
Reproduced on the pre-GL November 27 test executable
oblivion_one-f0aee71157761f8e. The entire assertion payload was identical,
including the first difference of 14995 texels. Do not weaken the
exactness assertion or attribute this existing failure to the new code.

Home default-feature release build was fresh (0.08s); the running
executable and target/release/oblivion-one had identical SHA256
3f203f3309fbb7b6c6220c920669e8d81ef04c5a07833de702afc102e54e9a13.
No restart, no commit. Current live hardware NVIDIA RTX 3060 Ti,
driver 620.73.04. Three 600-frame vkcube Wayland 800x600 runs:
median 132.117 client fps, 13.873% of one logical core, 5854 native
cycles/run, weighted CPU render 384.65 us over 2175 samples.
Historical Nov 30 comparison from client-buffer-release.md:
130.89 fps, 15.29% CPU, 6098 cycles/run, 440.27 us.
Observed CPU -9.27%, render -12.63%; different session, source revisions
and workload context, NOT a controlled isolated A/B. No claim of a
GL-only or reactor-only speedup. Real latency/long-run frame pacing and
controlled A/B remain open.

Across the three runs: zero KMS worker rejections, 4491 Wayland backend
dispatches for 4491 dispatch passes, 18319 unchanged timer plans
skipped, 3710 timerfd_settime attempts, 180 inline render fence samples,
2174 KMS eventfd writes and zero coalesced publications. The latter is
expected for serial completions in this workload; the burst regression
qualifies the coalescing mechanism, not its desktop-wide performance.

Raw logs and per-run JSON: /mnt/Aether/Desktop/GitHub/Typhon-target/
reactor-gl-*.log and reactor-gl-vkcube-*.json. The earlier /tmp patch
was lost on reboot; recreated the full prequalification diff at
/mnt/Aether/Desktop/GitHub/Typhon-target/reactor-gl-prequalification.patch.
