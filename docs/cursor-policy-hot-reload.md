# Live cursor policy programs (v1)

The cursor combined late-latch service margin is now a replaceable, stateless
policy module. This is not native library replacement or compositor hot restart.
After one deployment of a compositor supporting this endpoint, recompiling a
policy expression and replacing it needs no session restart.

    astreactl presentation cursor-program get
    astreactl presentation cursor-program load "budget us:200 add"
    astreactl presentation cursor-program load "slack half budget max"
    astreactl presentation cursor-program reset

The endpoint accepts version 1 and source; the reactor validates and compiles
it into at most eight bytecode instructions packed into one atomic u64.
Malformed requests preserve the last valid program. Reset selects the built-in
budget. Get reports the canonical expression or null for built-in mode.
Programs are session-local and do not persist across restart.

Postfix operands: budget (native residual budget in ns), slack (remaining
qualified deadline in ns), us:N (0 to 12700, multiples of 100).
Operators: add, sub (saturating), min, max, half. Final stack depth must be one.
There are no loops, pointers, callbacks, allocations or native code execution.
The result is clamped to at least the native budget; programs can veto optional
work by demanding more margin but cannot relax ownership or physical timing.
The worker samples the program once and reuses its computed budget at the
final gate. Atomic publication never changes an in-flight transaction.
Built-in mode performs an atomic load and no additional clock sample.

Scope: combined hardware-cursor late latch only. Existing cursor authority,
deferred independent motion, DRM/KMS ownership, primary deadline, and fallback
remain in the host. The module does not enable experimental flags. Additional
scheduler/render-graph hooks require their own contracts and qualification.

For A/B, hold flags and workload fixed, load a program, verify get, allow
in-flight work to settle, capture the trace, reset and repeat in alternating
order. Do not infer improvement from the isolated VM benchmark.
