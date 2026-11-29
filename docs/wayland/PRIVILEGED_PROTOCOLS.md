# Privileged Wayland protocol policy

## Input method and virtual keyboard

The server checks the Wayland peer credentials, rejects sandbox-context
clients, and requires an authenticated Astrea shell or a trusted executable
resolved from /proc/<pid>/exe. System paths for fcitx5, IBus, Maliit,
Squeekboard and wvkbd are allowed if installed. Custom installations and
automation tools must be explicitly added with the colon-separated
TYPHON_TRUSTED_INPUT_EXECUTABLES environment variable before compositor
startup. Use absolute executable paths; process names and argv are not
authorization.

Virtual keymaps are bounded, self-contained XKB text-v1 files; modifier
masks and group indices are checked against the map. Virtual keys go only
to the focused application, never the compositor shortcut dispatcher or
physical pressed-key set. Physical input, focus transfer and resource
destruction restore the physical keymap and release virtual-held keys.
Lock-screen text input and keyboard grabs are not forwarded to external
input methods, and virtual injection is disabled while locked.

## Other privileged interfaces

| Interface family | Current policy | Remaining work |
|---|---|---|
| Astrea private shell mutation | Capability-authenticated client | Keep privileged mutations on authenticated connection |
| Capture and foreign toplevel | Hidden from security-context clients | Per-source portal authorization for direct native clients |
| Data control | Hidden from security-context clients | Explicit clipboard manager/portal authorization |
| Session lock, layer shell | Hidden from security-context clients | Role-based authorization without breaking existing lockers/panels |
| XWayland shell | Explicit XWayland identity | Preserve generation checks |
| Security context | Nested sandbox contexts hidden | Review listener resource limits |

Unsandboxed desktop clients running under one UID are not a strong security
boundary. Executable authorization limits accidental or opportunistic protocol
access; it cannot contain a hostile process that can modify or control a
trusted executable. Full native-client isolation requires a broader sandbox
and portal policy. Capture, clipboard and shell policies are intentionally
not changed here to avoid silently breaking existing integrations.
