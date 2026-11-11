//! Unix control socket transport. Lines in, one JSON response line out.
//! The request meaning lives in `mod.rs`; this module only moves bytes.

use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            fs::FileTypeExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

use super::protocol::{MAX_REQUEST_LINE_BYTES, error_response};

const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// One response: a JSON line, optionally followed by raw bytes whose length
/// the JSON announces (`"bytes"`), e.g. a viewer frame.
pub struct Reply {
    pub value: serde_json::Value,
    pub payload: Option<Vec<u8>>,
}

impl From<serde_json::Value> for Reply {
    fn from(value: serde_json::Value) -> Self {
        Self {
            value,
            payload: None,
        }
    }
}

struct Client {
    stream: UnixStream,
    buffer: Vec<u8>,
}

pub struct ControlServer {
    listener: UnixListener,
    path: PathBuf,
    clients: Vec<Client>,
}

impl ControlServer {
    /// Binds `path`. A stale socket file left by a previous run is replaced;
    /// any other existing file is an error and is not touched.
    pub fn bind(path: &Path) -> io::Result<Self> {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_socket() => std::fs::remove_file(path)?,
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} exists and is not a socket", path.display()),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path: path.to_path_buf(),
            clients: Vec::new(),
        })
    }

    /// Listener first, then every accepted client.
    pub fn poll_fds(&self) -> Vec<RawFd> {
        std::iter::once(self.listener.as_raw_fd())
            .chain(self.clients.iter().map(|client| client.stream.as_raw_fd()))
            .collect()
    }

    /// Accepts new clients and serves complete request lines from the ready
    /// clients. `handle` maps one request line to one response value.
    pub fn service(&mut self, ready: &[RawFd], handle: &mut dyn FnMut(&str) -> Reply) {
        if ready.contains(&self.listener.as_raw_fd()) {
            self.accept_pending();
        }
        let mut index = 0;
        while index < self.clients.len() {
            let fd = self.clients[index].stream.as_raw_fd();
            if !ready.contains(&fd) {
                index += 1;
                continue;
            }
            if !self.serve_client(index, handle) {
                self.clients.remove(index);
            } else {
                index += 1;
            }
        }
    }

    fn accept_pending(&mut self) {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    // Clients stay blocking: they are only read after poll
                    // reports them readable, and writes get a timeout.
                    if stream.set_nonblocking(false).is_err()
                        || stream.set_write_timeout(Some(WRITE_TIMEOUT)).is_err()
                    {
                        continue;
                    }
                    self.clients.push(Client {
                        stream,
                        buffer: Vec::new(),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    eprintln!("headless: control accept failed: {error}");
                    break;
                }
            }
        }
    }

    /// Returns `false` when the client must be dropped.
    fn serve_client(&mut self, index: usize, handle: &mut dyn FnMut(&str) -> Reply) -> bool {
        let client = &mut self.clients[index];
        let mut chunk = [0u8; 4096];
        let read = match client.stream.read(&mut chunk) {
            Ok(0) => return false,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return true,
            Err(_) => return false,
        };
        client.buffer.extend_from_slice(&chunk[..read]);

        while let Some(position) = client.buffer.iter().position(|byte| *byte == b'\n') {
            let line_bytes: Vec<u8> = client.buffer.drain(..=position).collect();
            let line = String::from_utf8_lossy(&line_bytes[..line_bytes.len() - 1]);
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let response = if line.len() > MAX_REQUEST_LINE_BYTES {
                error_response("request line too long").into()
            } else {
                handle(line)
            };
            let mut encoded = response.value.to_string();
            encoded.push('\n');
            if client.stream.write_all(encoded.as_bytes()).is_err() {
                return false;
            }
            if let Some(payload) = response.payload
                && client.stream.write_all(&payload).is_err()
            {
                return false;
            }
        }

        if client.buffer.len() > MAX_REQUEST_LINE_BYTES {
            let mut encoded = error_response("request line too long").to_string();
            encoded.push('\n');
            let _ = client.stream.write_all(encoded.as_bytes());
            return false;
        }
        true
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
