# Fullscreen VRR anti-flicker guard

## Scope

This is a compositor mitigation for suspected low-framerate compensation
instability, not a driver LFC implementation or a measurement of panel Hz.
NVIDIA tracks related reports under issue 5374195. A monitor whose physical
brightness varies below its advertised VRR range may still need driver or
firmware fixes.

The default startup policy is automatic on NVIDIA PCI vendor 0x10de of the actual DRM device
that owns the scanout (resolved once via the open DRM file).
Other vendors retain existing behavior. Set the environment variable
`OBLIVION_ONE_VRR_FULLSCREEN_ANTIFLICKER=on` to opt in or `=off` to disable.
A valid EDID or user-provided lower bound is required. This does not change the
persistent VRR preference, which still controls whether VRR is allowed at all.

## Authority and cadence evidence

- One guard per output, scoped to the live cadence owner's root, generation
  and configured policy. A change of epoch breaks cadence training. The same
  owner can retain its latch across a short visibility interruption (5 s);
  switching to another root or an explicit policy/output reset drops it.
  Output reset retains the startup opt-in.
- Only owner-qualified primary completion timestamps with bounded uncertainty
  (at most 100 microseconds) train the guard, and only when the owner's
  commit sequence advances in the accepted direct lineage or frozen submitted
  composition snapshot. Duplicate content and cursor-only events do not
  train it. Primary owner-content intervals are a proxy, not measured client
  FPS or LFC proof. Long discontinuities and unqualified samples break
  training; compatibility paths lacking frozen owner evidence do not train.
- Close after a 500 ms observation window when at least two thirds of its
  intervals exceed the nominal floor period plus 200 microseconds and the
  mean is also below the floor rate, unless the stable-low exception below
  applies; or after at least four crossings with
  at least two observations on each side and each side comprising at least
  20% of the window. Near-boundary timestamp noise is ignored. This crossing
  detector uses owner cadence rather than secondary output flips.
- While blocked, use fixed-refresh presentation. Recovery requires a 2 s
  observation window after a minimum 2 s cooldown, mean rate at least roughly
  125% of the floor (capped to a feasible point on narrow ranges), at least
  90% of samples within the healthy band, and no sustained slow run over
  150 ms. Isolated four-vblank intervals on a 165 Hz display are tolerated.
  The stable-low exception may also authorize a retry after cooldown.
- Early relapses double cooldown up to 60 s; a healthy interval of 30 s
  resets the backoff on the next closure. Switch intervals do not train.
- Desktop policy remains separate. The shared admission verdict feeds the
  scheduler, direct and composited atomic paths, including KMS worker admission.
  READY transactions with obsolete VRR policy are safely retired and replanned
  using existing frame-batch and fence ownership; accepted/in-flight commits
  are not rewritten. The guard does not deliberately revoke Direct Scanout or
  hardware cursor capability. Independent tearing policy is preserved.

## Validation

Trace `native.vrr_cadence` exposes fullscreen guard enablement, blocked state,
reason, entry/recovery counters and cooldown deadline. Check actual VRR state
through `astreactl vrr capabilities connector=DP-1` and scanout state through
`astreactl doctor`. The doctor check `vrr.fullscreen_antiflicker` includes
enablement, latch, reason, owner root, last completed-window cadence,
cooldown deadline, entries and recoveries.

Required physical qualification: hold stable 100 FPS, then 42 FPS, then
oscillate around 48 FPS, then return to 100 FPS. Compare on/off runs at the
same settings; check monitor OSD and visually observe flicker, confirm KMS
VRR changes and scanout remains eligible. Include cursor movement, owner
switch, overlays, multi-output and suspend/resume. Reproduce with the same
driver and monitor; do not infer physical panel behavior solely from pageflips.

## Stable-low LFC candidate (T4.2)

Stable below-floor owner cadence is allowed by default when the anti-flicker
guard is active. Set `OBLIVION_ONE_VRR_STABLE_LOW=0` in the compositor startup
environment to restore the previous conservative behavior. This policy
persists across output recreation and explicit policy reset. Enabled by
user request before physical qualification; actual panel behavior is not
yet verified. The 500 ms observation window must contain
at least four intervals, all below the refresh floor by the existing
margin, with maximum interval at most 125% of minimum and at most 100 ms.
The observed interval window must also admit a common integer repetition
factor inside the advertised refresh range. This does not select a driver
multiplier. These are deliberately conservative policy bounds, not LFC capability
claims. Irregular low cadence and repeated floor crossings still close
the guard. After the existing cooldown, a stable fixed-refresh recovery
window safely below the floor (10% margin) may retry adaptive sync.
Early-relapse backoff, owner/epoch isolation and output policy veto remain.
No new frames, forced multiplier, modeset, or extra per-frame ioctl.
Verify actual panel behavior visually and compare the default vs candidate
under the same game, driver and monitor to qualify the new default; use the opt-out if flicker appears.
