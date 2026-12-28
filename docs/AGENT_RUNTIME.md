# Agent runtime

Typhon has two distinct agent paths. This describes source wiring in the 2026-12-20 checkout, not a new live qualification.

## Independent headless workspace

The explicit headless command enters src/headless/mod.rs, not physical DRM/KMS desktop bootstrap. By default it provides a 1920x1080 CPU-composited workspace; an explicit render node selects the GPU path. Shell selection is separate (auto, --shell, --no-shell). --sunshine-input requires --render-node. Native compositor startup does not silently fall back to headless or a host window.

src/headless/environment.rs owns a private runtime directory, temporary directory and session-bus setup. The instance has separate Wayland and control endpoints. Audio runtime sockets are intentionally linked through. This is session separation, not filesystem/process/UID sandboxing; do not assume applications cannot access the user's files or credentials. The isolated instance enables its own agent window access by default; that is not a grant in the physical desktop.

The headless modules agent.rs, control.rs, protocol.rs, gpu.rs, screenshot.rs, viewer.rs, sunshine_input.rs and typhon_control.rs implement lifecycle, control and capture. astreactl agent delegates to the oblivion-one agent client. See executable help for exact supported options; select the intended instance and never stop an unrelated desktop for testing.

## Native desktop access

src/compositor/agent_input.rs owns AgentSeat, application grants, pending confirmation, entered client state and wake deadlines. agent_control.rs validates typed requests and agent_pointer.rs draws a renderer-only visual pointer. Input is directed to a permitted client, rather than moving the human pointer or replacing its physical focus or held-key state.

Access is application-grant based. An allow request is pending, not an immediate grant; physical confirmation is required. Pending requests expire and incompatible requests are rejected. The physical emergency-stop binding clears access and pending confirmation. Explicit control revocation removes grants but leaves a pending request alone. Lock state blocks driving windows and confirming grants. Some sensitive application-ID classes are refused; application-ID filtering is not a complete identity or secret-isolation mechanism. Same-UID socket authentication does not establish independent agent identity or a strong sandbox.

The visible agent pointer is not an ordinary client surface, input target or window-list entry. Capture wakes a granted window and returns a foreign-toplevel identifier; the CLI captures via ext image-copy-capture using grim rather than receiving raw pixels on the control socket. Coordinates refer to the committed window surface tree, not physical desktop coordinates.

See [astreactl](astreactl.md) and [control plane](control-plane.md). Never bypass grant, focus, revocation or lock-screen restrictions.

## Qualification boundary

Persistent agent identity, durable orchestration, independent capability authorities and general isolation are not established by these APIs. Verify production callers and tests before extending the contract. Relevant validation includes authorization, expiry, lock, focus handoff, stale window IDs, capture, revocation, native/headless endpoint selection, and lack of interference with physical input. No live desktop or headless launch was performed for this documentation review.
