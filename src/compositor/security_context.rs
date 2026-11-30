//! `wp_security_context_manager_v1`: sandbox engines (Flatpak) hand the
//! compositor a listening socket for their apps. Clients that connect through
//! it carry the sandbox metadata and cannot see privileged globals (screen
//! capture, window lists, layer shell, session lock, input injection, the
//! Astrea shell protocols, nested security contexts).
//!
//! Each listener runs on its own thread, blocked in `poll(2)` on the listen
//! and close fds. Accepted connections cross to the compositor thread over a
//! channel; one byte on a wake socket (registered with the event loop as a
//! Wayland listener) makes the compositor insert them.

use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::{Receiver, Sender, channel};

use wayland_protocols::wp::security_context::v1::server::{
    wp_security_context_manager_v1, wp_security_context_v1,
};

use super::*;

/// Who a sandboxed client is, as told by its sandbox engine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::compositor) struct SecurityContextMetadata {
    pub(in crate::compositor) sandbox_engine: Option<String>,
    pub(in crate::compositor) app_id: Option<String>,
    pub(in crate::compositor) instance_id: Option<String>,
}

type AcceptedClient = (UnixStream, Arc<SecurityContextMetadata>);

#[derive(Debug)]
pub(in crate::compositor) struct SecurityContextRuntime {
    sender: Sender<AcceptedClient>,
    receiver: Receiver<AcceptedClient>,
    wake_writer: UnixStream,
    wake_reader: UnixStream,
}

impl SecurityContextRuntime {
    fn new() -> std::io::Result<Self> {
        let (wake_writer, wake_reader) = UnixStream::pair()?;
        wake_reader.set_nonblocking(true)?;
        wake_writer.set_nonblocking(true)?;
        let (sender, receiver) = channel();
        Ok(Self {
            sender,
            receiver,
            wake_writer,
            wake_reader,
        })
    }

    /// Readable when sandboxed connections are waiting.
    pub(in crate::compositor) fn wake_fd(&self) -> BorrowedFd<'_> {
        self.wake_reader.as_fd()
    }

    /// Connections accepted since the last call.
    pub(in crate::compositor) fn take_accepted(&self) -> Vec<AcceptedClient> {
        let mut drain = [0_u8; 64];
        while matches!((&self.wake_reader).read(&mut drain), Ok(read) if read > 0) {}
        self.receiver.try_iter().collect()
    }
}

/// Lazily created so headless helpers and tests that never see a sandbox do
/// not open the wake socket.
#[derive(Debug, Default)]
pub(in crate::compositor) struct SecurityContexts {
    runtime: Option<SecurityContextRuntime>,
}

impl SecurityContexts {
    pub(in crate::compositor) fn runtime(&mut self) -> Option<&SecurityContextRuntime> {
        if self.runtime.is_none() {
            match SecurityContextRuntime::new() {
                Ok(runtime) => self.runtime = Some(runtime),
                Err(error) => {
                    eprintln!("oblivion-one compositor: security context wake socket: {error}");
                }
            }
        }
        self.runtime.as_ref()
    }

    pub(in crate::compositor) fn existing_runtime(&self) -> Option<&SecurityContextRuntime> {
        self.runtime.as_ref()
    }
}

/// Whether a client connected through a security context.
pub(in crate::compositor) fn client_is_sandboxed(client: &Client) -> bool {
    client
        .get_data::<server::TyphonClientData>()
        .is_some_and(|data| data.security_context.is_some())
}

/// Raw keyboard injection and input-method grabs require an explicitly trusted
/// local executable, not merely an ordinary unsandboxed Wayland connection.
/// This is desktop policy, not a security boundary against hostile same-UID code.
pub(super) fn trusted_input_client(client: &Client, handle: &DisplayHandle) -> bool {
    if client_is_sandboxed(client) {
        return false;
    }
    let Ok(credentials) = client.get_credentials(handle) else {
        return false;
    };
    // SAFETY: geteuid only reads the calling process identity.
    if credentials.uid != unsafe { libc::geteuid() } || credentials.pid <= 0 {
        return false;
    }
    #[cfg(test)]
    if credentials.pid as u32 == std::process::id() {
        return true;
    }
    let Ok(executable) = std::fs::read_link(format!("/proc/{}/exe", credentials.pid)) else {
        return false;
    };
    trusted_input_executable(&executable)
}

fn trusted_input_executable(executable: &std::path::Path) -> bool {
    use std::path::PathBuf;
    use std::sync::OnceLock;
    static TRUSTED: OnceLock<Vec<PathBuf>> = OnceLock::new();
    let paths = TRUSTED.get_or_init(|| {
        let defaults = [
            "/usr/bin/fcitx5",
            "/usr/bin/ibus-daemon",
            "/usr/lib/ibus/ibus-wayland",
            "/usr/libexec/ibus-wayland",
            "/usr/lib/ibus/ibus-ui-gtk3",
            "/usr/libexec/ibus-ui-gtk3",
            "/usr/bin/maliit-keyboard",
            "/usr/bin/squeekboard",
            "/usr/bin/wvkbd-mobintl",
            "/usr/bin/wvkbd-deskintl",
        ];
        let extra = std::env::var_os("TYPHON_TRUSTED_INPUT_EXECUTABLES").unwrap_or_default();
        defaults
            .into_iter()
            .map(PathBuf::from)
            .chain(std::env::split_paths(&extra))
            .filter(|path| path.is_absolute())
            .filter_map(|path| path.canonicalize().ok())
            .collect()
    });
    paths.iter().any(|path| path == executable)
}

pub(super) fn register_security_context_global(display: &DisplayHandle) {
    display.create_global::<
        CompositorState,
        wp_security_context_manager_v1::WpSecurityContextManagerV1,
        _,
    >(protocols::versions::WP_SECURITY_CONTEXT_MANAGER_V1, ());
}

/// Accept connections on `listener` until `close_fd` hangs up.
fn run_listener(
    listener: UnixListener,
    close_fd: OwnedFd,
    metadata: Arc<SecurityContextMetadata>,
    sender: Sender<AcceptedClient>,
    mut wake: UnixStream,
) {
    loop {
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: close_fd.as_raw_fd(),
                events: 0,
                revents: 0,
            },
        ];
        // SAFETY: `fds` is a valid, exclusively borrowed array of two pollfds
        // whose descriptors stay open for the duration of the call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        let hangup = libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;
        if fds[1].revents & hangup != 0 || fds[0].revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
            return;
        }
        if fds[0].revents & libc::POLLIN == 0 {
            continue;
        }
        let Ok((stream, _)) = listener.accept() else {
            continue;
        };
        if sender.send((stream, metadata.clone())).is_err() {
            return;
        }
        let _ = wake.write(&[1]);
    }
}

#[derive(Debug, Default)]
pub(in crate::compositor) struct SecurityContextData {
    state: Mutex<SecurityContextDraft>,
}

#[derive(Debug, Default)]
struct SecurityContextDraft {
    listener: Option<UnixListener>,
    close_fd: Option<OwnedFd>,
    metadata: SecurityContextMetadata,
    committed: bool,
}

impl GlobalDispatch<wp_security_context_manager_v1::WpSecurityContextManagerV1, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wp_security_context_manager_v1::WpSecurityContextManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !client_is_sandboxed(&client)
    }
}

impl Dispatch<wp_security_context_manager_v1::WpSecurityContextManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wp_security_context_manager_v1::WpSecurityContextManagerV1,
        request: wp_security_context_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let wp_security_context_manager_v1::Request::CreateListener {
            id,
            listen_fd,
            close_fd,
        } = request
        else {
            return;
        };
        let listener = UnixListener::from(listen_fd);
        let valid_listener =
            listener.local_addr().is_ok() && listener.set_nonblocking(true).is_ok();
        let _context = data_init.init(
            id,
            SecurityContextData {
                state: Mutex::new(SecurityContextDraft {
                    listener: Some(listener),
                    close_fd: Some(close_fd),
                    ..SecurityContextDraft::default()
                }),
            },
        );
        if client_is_sandboxed(client) {
            state.post_protocol_error_deferred(
                client,
                resource,
                wp_security_context_manager_v1::Error::Nested,
                "security contexts cannot be nested",
            );
        } else if !valid_listener {
            state.post_protocol_error_deferred(
                client,
                resource,
                wp_security_context_manager_v1::Error::InvalidListenFd,
                "listen_fd is not a listening Unix socket",
            );
        }
    }
}

impl Dispatch<wp_security_context_v1::WpSecurityContextV1, SecurityContextData>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wp_security_context_v1::WpSecurityContextV1,
        request: wp_security_context_v1::Request,
        data: &SecurityContextData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, wp_security_context_v1::Request::Destroy) {
            return;
        }
        let Ok(mut draft) = data.state.lock() else {
            return;
        };
        if draft.committed {
            state.post_protocol_error_deferred(
                client,
                resource,
                wp_security_context_v1::Error::AlreadyUsed,
                "security context already committed",
            );
            return;
        }
        let set = |slot: &mut Option<String>, value: String| {
            if slot.is_some() {
                return Err("metadata already set");
            }
            *slot = Some(value);
            Ok(())
        };
        let result = match request {
            wp_security_context_v1::Request::SetSandboxEngine { name } => {
                set(&mut draft.metadata.sandbox_engine, name)
            }
            wp_security_context_v1::Request::SetAppId { app_id } => {
                set(&mut draft.metadata.app_id, app_id)
            }
            wp_security_context_v1::Request::SetInstanceId { instance_id } => {
                set(&mut draft.metadata.instance_id, instance_id)
            }
            wp_security_context_v1::Request::Commit => {
                draft.committed = true;
                let (Some(listener), Some(close_fd)) =
                    (draft.listener.take(), draft.close_fd.take())
                else {
                    return;
                };
                let Some(runtime) = state.security_contexts.runtime() else {
                    return;
                };
                let (sender, wake) = (runtime.sender.clone(), runtime.wake_writer.try_clone());
                let Ok(wake) = wake else {
                    return;
                };
                let metadata = Arc::new(draft.metadata.clone());
                let spawned = std::thread::Builder::new()
                    .name("typhon-security-context".to_owned())
                    .spawn(move || run_listener(listener, close_fd, metadata, sender, wake));
                if let Err(error) = spawned {
                    eprintln!("oblivion-one compositor: security context listener: {error}");
                }
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(message) = result {
            state.post_protocol_error_deferred(
                client,
                resource,
                wp_security_context_v1::Error::AlreadySet,
                message,
            );
        }
    }
}
